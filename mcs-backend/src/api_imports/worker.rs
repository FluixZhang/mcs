//! Job orchestration: asynchronous archive analysis and durable installation.
//!
//! Analysis never touches the application gate while downloading or hashing, so
//! long provider downloads cannot block instance lifecycle operations. Heavy
//! filesystem work (extraction, manifest parsing, whole-file hashing) runs on the
//! blocking pool with progress and cancellation checks. Installation uses the real
//! installer pipelines, forwards their progress to the job, and registers durably
//! before reporting success.
use super::archive::{self, Parsed, ShaAlgo};
use super::remote::{self, FileRef, Resolved};
use super::{loader_slug, BaseInstallInput, Coordinator, InstallInput, Record, RemoteRequest};
use crate::application::StoredInstance;
use crate::fetcher::ArtifactFetcher;
use crate::instance::ModpackOriginInfo;
use crate::installer::loader::LoaderInstaller;
use crate::installer::{
    InMemoryInstallStore, InstallOptions, InstallProgressEvent, InstallRequest, InstallService,
    InstallTarget, LogLevel,
};
use crate::jvm::{DefaultJvmRuleEngine, JvmError, JvmManager, JvmRequirement, JvmRuleEngine};
use crate::modpack::{ModLoaderType, ModpackProvider, ModpackSearchQuery};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::fetcher::sources;
const PROGRESS_FLUSH: Duration = Duration::from_millis(200);

struct SourceMatch {
    source: Option<Value>,
    origin: Option<ModpackOriginInfo>,
    resource: Option<Value>,
    warnings: Vec<String>,
}

fn file_resource(file: &FileRef) -> Value {
    json!({
        "file_id": file.file_id,
        "filename": file.filename,
        "sha1": file.sha1,
        "server_pack": file.server_pack,
        "role": if file.server_pack { "server" } else { "default" },
    })
}

/// Resource metadata exposed to the frontend so it can confirm exactly which
/// file was used and whether the server pack was preferred. `preferred` is the
/// file chosen for installation; `release_id` is the release the user selected.
fn resource_json(
    preferred: &FileRef,
    release_id: &str,
    uploaded_file_id: Option<&str>,
    selection_reason: &str,
    metadata_source: &str,
) -> Value {
    json!({
        "server_pack": preferred.server_pack,
        "role": if preferred.server_pack { "server" } else { "default" },
        "selection_reason": selection_reason,
        "uploaded_file_id": uploaded_file_id,
        "selected_release_id": release_id,
        "selected": file_resource(preferred),
        "installed": file_resource(preferred),
        "installed_download_url": preferred.download_url,
        "metadata_source": metadata_source,
    })
}

impl Coordinator {
    pub(crate) async fn analyze_job(
        self: &Arc<Self>,
        id: String,
        remote: Option<(RemoteRequest, u64)>,
    ) {
        let _permit = self.analysis_gate.clone().acquire_owned().await.ok();
        let outcome = self.analyze(&id, remote).await;
        // Inspection scratch is only needed while parsing; the immutable archive
        // is retained for the installation phase.
        let _ = std::fs::remove_dir_all(self.dir(&id).join("inspection"));
        self.finish(&id, outcome);
    }

    async fn analyze(
        self: &Arc<Self>,
        id: &str,
        remote: Option<(RemoteRequest, u64)>,
    ) -> Result<Value, String> {
        let archive_path = self.dir(id).join("archive.zip");
        let inspection = self.dir(id).join("inspection");
        let mut warnings = Vec::new();
        let mut remote_info: Option<Resolved> = None;
        let remote_budget = remote.as_ref().map(|(_, budget)| *budget).unwrap_or(0);

        if let Some((request, budget)) = remote.as_ref() {
            if self.cancelled(id) {
                return Err("Import cancelled".into());
            }
            self.log(id, "download", 8.0, "Downloading the selected provider archive")?;
            // Stream byte progress into `progress_detail` (throttled to ~10/s) so
            // the bar moves without a log line per chunk.
            let progress_coordinator = self.clone();
            let progress_id = id.to_string();
            let mut last_flush = Instant::now();
            let mut first = true;
            let on_progress = move |current: u64, total: Option<u64>| {
                let is_final = total.is_some_and(|total| total > 0 && current >= total);
                if first || is_final || last_flush.elapsed() >= Duration::from_millis(100) {
                    first = false;
                    last_flush = Instant::now();
                    let percent = match total {
                        Some(total) if total > 0 => {
                            8.0 + 14.0 * (current.min(total) as f64 / total as f64)
                        }
                        _ => 8.0,
                    };
                    let _ = progress_coordinator.progress_detail(
                        &progress_id,
                        "download",
                        percent,
                        json!({
                            "current": current,
                            "total": total.unwrap_or(0),
                            "unit": "bytes",
                            "label": "downloading",
                        }),
                    );
                }
            };
            let cancel_task = self.clone();
            let cancel_id = id.to_string();
            let log_task = self.clone();
            let log_id = id.to_string();
            let options = crate::fetcher::types::ArtifactDownloadOptions {
                max_bytes: *budget,
                reject_redirects: false,
                official_origin: None,
                cancelled: Some(Arc::new(move || cancel_task.cancelled(&cancel_id))),
                log: Some(Arc::new(move |message| {
                    let _ = log_task.mutate(&log_id, |r| super::push_log(r, "download", "info", &message));
                })),
            };
            let resolved = remote::download_with_options(
                &self.http,
                self.fetcher.as_ref(),
                request,
                &archive_path,
                *budget,
                options,
                on_progress,
            )
            .await?;
            let origin = resolved.origin.clone();
            let filename = resolved.filename.clone();
            let sha1 = resolved.sha1.clone();
            let _ = self.mutate(id, |record| {
                record.origin = Some(origin);
                record.snapshot["filename"] = json!(filename);
            });
            self.log(
                id,
                "download",
                22.0,
                &match sha1 {
                    Some(sha1) => format!("Provider archive downloaded and verified (sha1 {sha1})"),
                    None => "Provider archive downloaded from a trusted CDN".to_string(),
                },
            )?;
            remote_info = Some(resolved);
        }

        if self.cancelled(id) {
            return Err("Import cancelled".into());
        }
        self.log(id, "extraction", 28.0, "Extracting archive into the private inspection directory")?;
        let (extract_entries, extract_bytes) =
            extract_with_progress(self.clone(), id, &archive_path, &inspection).await?;
        self.log(
            id,
            "extraction",
            46.0,
            &format!(
                "Archive extracted within the bounded limits ({extract_entries} entries, {})",
                crate::foundation_cache::format_bytes(extract_bytes)
            ),
        )?;

        if self.cancelled(id) {
            return Err("Import cancelled".into());
        }
        self.log(id, "identify", 52.0, "Identifying the modpack manifest")?;
        let parse_dir = inspection.clone();
        let parsed_attempt = tokio::task::spawn_blocking(move || archive::parse(&parse_dir))
            .await
            .map_err(|_| "Manifest parsing task failed".to_string())?;
        let (parsed, metadata_source, early_match) = match parsed_attempt {
            Ok(parsed) => (parsed, "archive_manifest".to_string(), None),
            Err(parse_error) => {
                if let Some(client_url) = remote_info
                    .as_ref()
                    .and_then(|resolved| resolved.client_manifest_url.clone())
                {
                    // A provider server pack normally has no manifest. Derive
                    // trusted metadata from the paired client manifest instead.
                    self.log(
                        id,
                        "identify",
                        56.0,
                        "Server archive has no manifest; reading the paired client manifest for metadata",
                    )?;
                    let parsed = self.read_client_manifest(id, &client_url, remote_budget).await?;
                    (parsed, "client_manifest".to_string(), None)
                } else {
                    // A locally uploaded official server ZIP has no manifest. It
                    // must be identified against provider resources by exact hash
                    // before requiring any client manifest; the paired client then
                    // supplies MC/loader/Java. Unknown archives stay an explicit error.
                    let filename_hint = self.filename_hint(id);
                    self.log(
                        id,
                        "identify",
                        56.0,
                        "Archive has no manifest; identifying it against provider resources",
                    )?;
                    let (matched, parsed) = self
                        .match_source_unparsed(id, &archive_path, filename_hint.as_deref(), remote_budget)
                        .await
                        .map_err(|error| format!("{parse_error} ({error})"))?;
                    (parsed, "client_manifest".to_string(), Some(matched))
                }
            }
        };
        // A PrismLauncher instance export carries its own trusted component
        // metadata, so it does not need the paired client manifest.
        let metadata_source = if parsed.layout == "prism_instance" {
            "mmc_pack".to_string()
        } else {
            metadata_source
        };
        warnings.extend(parsed.warnings.iter().cloned());
        self.log(
            id,
            "identify",
            62.0,
            &format!(
                "Detected {} manifest for '{}'",
                parsed.format,
                parsed.name.clone().unwrap_or_default()
            ),
        )?;

        if self.cancelled(id) {
            return Err("Import cancelled".into());
        }
        self.log(id, "java", 68.0, "Resolving the required Java major version")?;
        let (java_major, java_source) =
            resolve_java_major(&self.http, &self.manifest_url().await, &parsed.mc_version, parsed.loader)
                .await?;
        if java_source != "mojang" {
            warnings.push(format!(
                "Java requirement resolved from built-in rules ({java_source}); Mojang version metadata was unavailable or did not declare javaVersion"
            ));
        }
        self.log(
            id,
            "java",
            78.0,
            &format!("Minecraft {} requires Java {java_major} ({java_source})", parsed.mc_version),
        )?;

        if self.cancelled(id) {
            return Err("Import cancelled".into());
        }
        self.log(id, "provider_match", 82.0, "Matching the archive against provider metadata")?;
        let matched = if let Some(early) = early_match {
            early
        } else if let Some(resolved) = &remote_info {
            SourceMatch {
                source: Some(origin_to_source(&resolved.origin, "provider_download", resolved.version_number.as_deref())),
                origin: Some(resolved.origin.clone()),
                resource: None,
                warnings: resolved.warnings.clone(),
            }
        } else {
            match_source(Some(self.config_store.as_ref()), self.fetcher.as_ref(), &self.http, &parsed, &archive_path).await
        };
        warnings.extend(matched.warnings.iter().cloned());
        let resource = if let Some(resolved) = &remote_info {
            Some(resource_json(
                &resolved.installed,
                &resolved.selected.file_id,
                None,
                &resolved.selection_reason,
                &metadata_source,
            ))
        } else {
            matched.resource.clone()
        };
        if let Some(origin) = &matched.origin {
            let origin = origin.clone();
            let _ = self.mutate(id, |record| record.origin = Some(origin));
        }
        self.log(
            id,
            "provider_match",
            90.0,
            if matched.source.is_some() {
                "Archive verified against provider metadata"
            } else {
                "Archive kept as an unverified local import"
            },
        )?;

        let server_pack_selected = resource
            .as_ref()
            .and_then(|value| value.get("server_pack"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // A provider "server pack" may still be a launcher instance (for example a
        // PrismLauncher ZIP) rather than an out-of-the-box server. Honour the
        // provider flag as preferred, but warn that construction is still needed.
        if server_pack_selected && !archive::server_entrypoint_ready(&inspection) {
            warnings.push(
                "服务端包不是开箱即用服务端（未检测到可运行入口，例如 PrismLauncher 实例），安装时需要构建服务端"
                    .to_string(),
            );
        }
        // Local upload substitution: when the uploaded client matched a release
        // with a downloadable linked server pack, download the verified server
        // bytes and replace the uploaded archive so only one archive is retained.
        // The upload's fingerprint/identity stays in `source`.
        if remote_info.is_none() && server_pack_selected {
            let installed_url = resource
                .as_ref()
                .and_then(|value| value.get("installed_download_url"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let installed_sha1 = resource
                .as_ref()
                .and_then(|value| value.pointer("/installed/sha1"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Some(url) = installed_url {
                self.log(
                    id,
                    "provider_match",
                    92.0,
                    "Downloading the preferred server pack to replace the uploaded bytes",
                )?;
                let temp = self.dir(id).join("server-archive.zip");
                let extra_budget = self.archive_budget().await.ok_or("导入缓存配额不足，请清理已完成任务")?;
                remote::download_extra_with_fetcher(
                    &self.http,
                    self.fetcher.as_ref(),
                    &url,
                    &temp,
                    extra_budget,
                    installed_sha1.as_deref(),
                )
                .await?;
                let _ = std::fs::remove_file(&archive_path);
                std::fs::rename(&temp, &archive_path)
                    .map_err(|_| "Cannot swap in the verified server archive".to_string())?;
                self.log(
                    id,
                    "provider_match",
                    95.0,
                    "Replaced the uploaded bytes with the verified preferred server pack",
                )?;
            }
        }

        let name = parsed
            .name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                matched
                    .source
                    .as_ref()
                    .and_then(|source| source.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "Imported modpack".to_string());
        // Prefer the provider release version the user actually selected (for example
        // The frontend displays the human-readable release name the user selected (for
        // example "Wilderness Bound Update 26.3"), never the raw version_number. The
        // archive's own `versionId` can be a stale internal value (this BMC2 pack
        // declares `v1`), so it is only a fallback and is also exposed separately as
        // `archive_version`.
        let pack_version = matched
            .source
            .as_ref()
            .and_then(|source| {
                source
                    .get("version_name")
                    .and_then(Value::as_str)
                    .or_else(|| source.get("version_number").and_then(Value::as_str))
            })
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| parsed.pack_version.clone());
        let suggested_id = match self.app.suggest_instance_id(&name).await {
            Ok(id) => id,
            Err(error) => {
                warnings.push(format!(
                    "Could not allocate a unique suggested instance ID automatically: {error}"
                ));
                slug_fallback(&name)
            }
        };

        let result = json!({
            "name": name,
            "suggested_id": suggested_id,
            "pack_version": pack_version,
            "archive_version": parsed.pack_version,
            "mc_version": parsed.mc_version,
            "loader": parsed.loader,
            "loader_version": parsed.loader_version,
            "java_major": java_major,
            "java_source": java_source,
            "format": parsed.format,
            "mod_count": parsed.mod_count,
            "source": matched.source,
            "resource": resource,
            "dependencies": parsed.dependencies,
            "warnings": warnings,
        });
        self.log(id, "ready", 100.0, "Analysis complete")?;
        Ok(result)
    }

    fn filename_hint(&self, id: &str) -> Option<String> {
        self.jobs.lock().ok().and_then(|jobs| {
            jobs.get(id)
                .and_then(|record| record.snapshot.get("filename"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
    }

    /// Download and parse a paired client archive, returning only its metadata.
    async fn read_client_manifest(&self, id: &str, url: &str, budget: u64) -> Result<Parsed, String> {
        let temp = self.dir(id).join("client-manifest.zip");
        let temp_inspection = self.dir(id).join("client-inspection");
        remote::download_extra_with_fetcher(&self.http, self.fetcher.as_ref(), url, &temp, budget, None).await?;
        let extract_archive = temp.clone();
        let extract_dest = temp_inspection.clone();
        let parsed = tokio::task::spawn_blocking(move || {
            archive::extract_with_progress(&extract_archive, &extract_dest, &|| false, |_, _, _| {})?;
            archive::parse(&extract_dest)
        })
        .await
        .map_err(|_| "Client manifest parsing task failed".to_string())??;
        let _ = std::fs::remove_file(&temp);
        let _ = std::fs::remove_dir_all(&temp_inspection);
        Ok(parsed)
    }

    /// Identify an archive without a manifest by exact provider hash match, then
    /// derive trusted MC/loader metadata from its paired client manifest. Never
    /// guesses: an unmatched archive returns an explicit error.
    async fn match_source_unparsed(
        &self,
        id: &str,
        archive: &Path,
        filename_hint: Option<&str>,
        budget: u64,
    ) -> Result<(SourceMatch, Parsed), String> {
        let sha1 = whole_archive_hash(archive, ShaAlgo::Sha1).await?;
        let keyword = filename_hint.map(normalize_filename_hint).unwrap_or_default();
        let query = ModpackSearchQuery {
            keyword: Some(keyword),
            provider: Some(ModpackProvider::CurseForge),
            limit: 10,
            ..Default::default()
        };
        let search = self
            .fetcher
            .search_modpacks(&query)
            .await
            .map_err(|error| format!("CurseForge identification unavailable: {error}"))?;
        for hit in search.hits.iter().take(10) {
            let Ok(mod_id) = hit.raw_id.parse::<u64>() else {
                continue;
            };
            let Ok(files) = self.fetcher.resolve_curseforge_mod_files(mod_id).await else {
                continue;
            };
            let Some(matched) = files.iter().find(|file| {
                file.sha1
                    .as_deref()
                    .is_some_and(|hash| hash.eq_ignore_ascii_case(&sha1))
            }) else {
                continue;
            };
            let client = if matched.is_server_pack {
                files
                    .iter()
                    .find(|file| file.server_pack_file_id == Some(matched.id) && !file.is_server_pack)
            } else {
                Some(matched)
            };
            let Some(client) = client else {
                return Err(
                    "Matched a CurseForge resource but could not locate its paired client manifest".into(),
                );
            };
            let Some(client_url) = client.download_url.clone() else {
                return Err(
                    "The paired client manifest is author-restricted; upload the client pack instead"
                        .into(),
                );
            };
            let client_parsed = self.read_client_manifest(id, &client_url, budget).await?;
            let parsed = Parsed {
                format: "server",
                layout: "server_pack",
                name: client_parsed.name,
                pack_version: client_parsed.pack_version,
                mc_version: client_parsed.mc_version,
                loader: client_parsed.loader,
                loader_version: client_parsed.loader_version,
                mod_count: client_parsed.mod_count,
                dependencies: client_parsed.dependencies,
                warnings: client_parsed.warnings,
            };
            let installed_id = matched.id.to_string();
            let release_id = client.id.to_string();
            let installed_ref = FileRef {
                file_id: installed_id.clone(),
                filename: matched.file_name.clone(),
                sha1: matched.sha1.clone(),
                server_pack: true,
                download_url: None,
            };
            let resource = resource_json(
                &installed_ref,
                &release_id,
                Some(&installed_id),
                if matched.is_server_pack {
                    "uploaded_server_pack"
                } else {
                    "uploaded_client_release"
                },
                "client_manifest",
            );
            let source = json!({
                "provider": "curseforge",
                "project_id": mod_id.to_string(),
                "version_id": release_id,
                "name": hit.name,
                "version_name": if client.display_name.trim().is_empty() { client.file_name.clone() } else { client.display_name.clone() },
                "version_number": client.file_name.clone(),
                "slug": hit.slug,
                "icon_url": hit.icon_url,
                "website_url": format!("https://www.curseforge.com/minecraft/modpacks/{}", hit.slug),
                "summary": hit.summary,
                "verified": true,
                "match": "sha1",
                "uploaded_file_id": installed_id,
                "selected_release_id": release_id,
                "installed_file_id": matched.id.to_string(),
            });
            let mut file_hashes = HashMap::new();
            if let Some(sha1) = &matched.sha1 {
                file_hashes.insert("sha1".to_string(), sha1.clone());
            }
            let origin = ModpackOriginInfo {
                provider: ModpackProvider::CurseForge,
                project_id: mod_id.to_string(),
                project_name: hit.name.clone(),
                project_slug: Some(hit.slug.clone()),
                version_id: release_id,
                version_name: if client.display_name.trim().is_empty() { client.file_name.clone() } else { client.display_name.clone() },
                icon_url: hit.icon_url.clone(),
                summary: Some(hit.summary.clone()),
                website_url: Some(format!(
                    "https://www.curseforge.com/minecraft/modpacks/{}",
                    hit.slug
                )),
                file_hashes,
                disabled: false,
            };
            return Ok((
                SourceMatch {
                    source: Some(source),
                    origin: Some(origin),
                    resource: Some(resource),
                    warnings: Vec::new(),
                },
                parsed,
            ));
        }
        Err(
            "Uploaded archive does not match any known CurseForge resource; it is unsupported or unknown"
                .into(),
        )
    }

    pub(crate) async fn run_install(
        self: &Arc<Self>,
        install_id: &str,
        request: &InstallInput,
        import: Record,
    ) -> Result<Value, String> {
        self.log(install_id, "prepare", 5.0, "Preparing the installation from the analyzed archive")?;
        let import_id = import
            .snapshot
            .get("id")
            .and_then(Value::as_str)
            .ok_or("Import identifier is missing")?
            .to_string();
        let import_result = import
            .snapshot
            .get("result")
            .cloned()
            .ok_or("Import analysis result is missing")?;
        let format = import_result
            .get("format")
            .and_then(Value::as_str)
            .ok_or("Import format is missing")?
            .to_string();
        let mc_version = import_result
            .get("mc_version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let loader = import_result
            .get("loader")
            .cloned()
            .unwrap_or(Value::Null);
        let loader_version = import_result
            .get("loader_version")
            .cloned()
            .unwrap_or(Value::Null);
        let server_pack = import_result
            .pointer("/resource/server_pack")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let official_java = import_result
            .get("java_major")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let archive_path = self.dir(&import_id).join("archive.zip");
        if !archive_path.is_file() {
            return Err("Analyzed archive is no longer available; upload or import it again".into());
        }
        let target_dir = self.app.config().instances_root.join(&request.instance_id);
        // A provider server archive carries no manifest, so the installer needs
        // the trusted MC/loader metadata explicitly. `loader`/`loader_version` are
        // normalized from the analysis result (null/empty -> None); the Java rule
        // engine below still pins the Mojang-declared major for the install.
        let target = if server_pack {
            InstallTarget::ServerArchive {
                archive_path,
                mc_version: mc_version.clone(),
                loader: loader_from_value(&loader),
                loader_version: loader_version_from_value(&loader_version),
                origin: import.origin.clone(),
            }
        } else {
            InstallTarget::LocalArchive {
                archive_path,
                format,
                origin: import.origin.clone(),
            }
        };
        let install_request = InstallRequest {
            instance_id: request.instance_id.clone(),
            instance_name: request.name.clone(),
            target_dir: target_dir.clone(),
            target,
            // No force overwrite and no client-supplied JVM memory: the installer
            // default memory policy applies. EULA is written only when explicitly agreed.
            options: InstallOptions {
                agree_eula: request.agree_eula,
                max_memory_mb: None,
                force_overwrite: false,
            },
        };
        // The Mojang-declared Java major governs the real installation, not just the
        // preview. A per-job rule engine pins resolution to that major while keeping
        // strict legacy bounds (e.g. Forge on Java 8).
        let rule_engine: Arc<dyn JvmRuleEngine> = if official_java > 0 {
            Arc::new(OfficialJavaRuleEngine::new(mc_version.clone(), official_java))
        } else {
            Arc::new(DefaultJvmRuleEngine::new())
        };
        let service = self.per_job_service(install_id, rule_engine);

        self.log(install_id, "install", 20.0, "Running the installer pipeline")?;
        let (progress_tx, progress_rx) = tokio::sync::mpsc::unbounded_channel::<InstallProgressEvent>();
        let logger = {
            let coordinator = self.clone();
            let install_id = install_id.to_string();
            tokio::spawn(async move { forward_progress(coordinator, install_id, progress_rx).await })
        };
        let result = service.install_with_progress(install_request, None, Some(progress_tx)).await;
        let _ = logger.await;
        let result = result.map_err(|error| {
            if let crate::installer::InstallerError::ManualModsRequired(mods) = &error {
                let _ = self.mutate(install_id, |record| {
                    if record.snapshot["status"] == "cancelled" { return; }
                    record.snapshot["status"] = json!("blocked");
                    record.snapshot["stage"] = json!("awaiting_restricted_mods");
                    record.snapshot["manual_mods"] = json!(mods);
                    record.snapshot["blocker"] = json!({"reason": "awaiting_restricted_mods", "message": "需要人工介入：请下载并上传以下模组，全部校验通过后继续安装。"});
                    super::push_log(record, "awaiting_restricted_mods", "warn", "需要人工介入：部分模组限制第三方下载，已保留任务，等待上传指定版本。");
                });
            }
            format!("Installation failed: {error}")
        })?;

        let (stored, history) = self
            .register_durably(install_id, &request.name, result)
            .await?;
        let mut value = import_result;
        value["instance"] = match serde_json::to_value(&stored) {
            Ok(instance) => instance,
            Err(_) => {
                value["instance_view_warning"] = json!("instance_created_view_unavailable");
                json!({"metadata": {"id": stored.metadata.id}})
            }
        };
        value["instance_created"] = json!(true);
        value["installation_history"] = history;
        if self.log(install_id, "complete", 100.0, "Installation registered durably").is_err() {
            value["task_log_warning"] = json!("instance_created_task_log_unavailable");
        }
        Ok(value)
    }

    /// Build the per-job installer service. The rule engine is pinned to this
    /// job's Java resolution so a concurrent import cannot change the target major.
    fn per_job_service(&self, install_id: &str, rule_engine: Arc<dyn JvmRuleEngine>) -> InstallService {
        let jvm = Arc::new(JvmManager::new(
            self.jvm_store.clone(),
            self.jvm_probe.clone(),
            rule_engine,
            self.jvm_release.clone(),
            self.jvm_downloader.clone(),
            self.runtimes_root.clone(),
        ));
        let install_store = Arc::new(InMemoryInstallStore::new());
        InstallService::new(
            install_store.clone(),
            install_store,
            self.config_store.clone(),
            jvm,
            self.fetcher.clone(),
            self.dir(install_id).join("installer"),
        )
    }

    /// Only this invocation's successful durable result establishes binding.
    /// Registration errors can occur after a database commit (e.g. supervisor
    /// restore), so preserve the tree and never infer success from a same-ID get.
    async fn register_durably(
        &self,
        install_id: &str,
        name: &str,
        result: crate::installer::InstallResult,
    ) -> Result<(StoredInstance, Value), String> {
        self.log(install_id, "register", 88.0, "Registering the instance durably")?;
        // Passing None avoids the core's fallible *post-commit* log path. The
        // adapter retains its own explicitly-owned log after confirmed success.
        let stored = self.app.register_install_result_logged(name.to_string(), result, None).await
            .map_err(|_| "Installation registration was not confirmed; the installed directory was preserved for recovery. No successful binding was inferred".to_string())?;
        let history = self.record_registered_install(install_id, &stored).await;
        Ok((stored, history))
    }

    /// Create a real base server (vanilla or a loader) without any uploaded
    /// archive. Java is resolved from Mojang metadata when available and pinned
    /// for this job; when Mojang declares no `javaVersion` the built-in rule
    /// engine is used and the fallback is reported explicitly, never guessed.
    pub(crate) async fn run_base_install(
        self: &Arc<Self>,
        install_id: &str,
        request: BaseInstallInput,
        loader: Option<ModLoaderType>,
        loader_version: Option<String>,
    ) -> Result<Value, String> {
        let mc_version = request.mc_version.clone();
        self.log(
            install_id,
            "prepare",
            5.0,
            &format!("Preparing the base server for Minecraft {mc_version}"),
        )?;

        let versions_svc = self.app.server_versions();
        let flags = versions_svc.feature_flags().await;
        let catalog_ready = versions_svc.metadata().active_generation().is_ok();

        // Unified Java resolution: prefer verified Mojang requirement from local catalog.
        let (java_major, java_source) = if flags.use_local_catalog && catalog_ready {
            let res = versions_svc
                .resolve_java(&mc_version, loader)
                .await
                .map_err(|e| format!("Failed to resolve Java requirement from catalog: {e}"))?;
            (res.java_major, res.source.to_string())
        } else {
            resolve_java_major(&self.http, &self.manifest_url().await, &mc_version, loader).await?
        };
        let mut warnings = Vec::new();
        if java_source == "mojang" {
            self.log(
                install_id,
                "java",
                12.0,
                &format!("Minecraft {mc_version} requires Java {java_major} (Mojang javaVersion)"),
            )?;
        } else {
            warnings.push(format!(
                "Java requirement resolved from built-in rules ({java_source}); Mojang version metadata was unavailable or did not declare javaVersion"
            ));
            self.log(
                install_id,
                "java",
                12.0,
                &format!("Minecraft {mc_version} requires Java {java_major} ({java_source})"),
            )?;
        }
        let rule_engine: Arc<dyn JvmRuleEngine> = if java_source == "mojang" {
            Arc::new(OfficialJavaRuleEngine::new(mc_version.clone(), java_major))
        } else {
            Arc::new(DefaultJvmRuleEngine::new())
        };
        let target_dir = self.app.config().instances_root.join(&request.instance_id);

        // Single StagingGuard transaction for both Vanilla and Loader base installs so
        // any loader failure leaves zero partial files in `target_dir`.
        let mut result = if let Some(loader) = loader {
            let jvm_manager = JvmManager::new(
                self.jvm_store.clone(),
                self.jvm_probe.clone(),
                rule_engine,
                self.jvm_release.clone(),
                self.jvm_downloader.clone(),
                self.runtimes_root.clone(),
            );
            let jvm_res = jvm_manager
                .resolve_or_ensure(&mc_version, Some(loader), None)
                .await
                .map_err(|e| format!("Failed to prepare Java runtime: {e}"))?;
            let java_path = jvm_res.matched_jvm.java_path;

            let staging_root = self.app.config().data_root().join("install-staging");
            let guard = crate::installer::staging::StagingGuard::create(&staging_root, install_id)
                .await
                .map_err(|e| format!("Failed to create staging sandbox: {e}"))?;
            let staging_dir = guard.path();

            self.log(install_id, "download_server_jar", 25.0, "Preparing verified Mojang server.jar inside private staging")?;
            let v_meta = if flags.use_manifest_installer && catalog_ready {
                if let Ok(asset) = versions_svc.resolve_vanilla_server_asset(&mc_version).await {
                    if let (Some(url), Some(sha1)) = (asset.url, asset.hash_value) {
                        crate::fetcher::types::VanillaServerMeta {
                            mc_version: mc_version.clone(),
                            download_url: url,
                            sha1,
                            size_bytes: asset.size_bytes,
                        }
                    } else {
                        self.fetcher
                            .resolve_vanilla_server(&mc_version)
                            .await
                            .map_err(|e| format!("Failed to resolve vanilla server metadata: {e}"))?
                    }
                } else {
                    self.fetcher
                        .resolve_vanilla_server(&mc_version)
                        .await
                        .map_err(|e| format!("Failed to resolve vanilla server metadata: {e}"))?
                }
            } else {
                self.fetcher
                    .resolve_vanilla_server(&mc_version)
                    .await
                    .map_err(|e| format!("Failed to resolve vanilla server metadata: {e}"))?
            };

            let staging_server_jar = staging_dir.join("server.jar");
            let base_hit = crate::installer::vanilla::place_base(self.fetcher.as_ref(), &v_meta, &staging_server_jar)
                .await
                .map_err(|e| format!("Failed to place vanilla server.jar: {e}"))?;
            let base_size = tokio::fs::metadata(&staging_server_jar)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            self.log(
                install_id,
                "download_server_jar",
                45.0,
                &format!(
                    "server.jar ready ({}, cache_hit: {})",
                    crate::foundation_cache::format_bytes(base_size),
                    base_hit
                ),
            )?;

            if request.agree_eula {
                tokio::fs::write(
                    staging_dir.join("eula.txt"),
                    b"# Generated by MCS Installer\neula=true\n",
                )
                .await
                .map_err(|e| format!("Failed to write eula.txt: {e}"))?;
            }
            crate::installer::staging::ensure_pause_when_empty_disabled(staging_dir)
                .await
                .map_err(|e| format!("Failed to configure server.properties: {e}"))?;

            let version = loader_version.clone().unwrap_or_default();
            let raw = format!("{}-{}", loader_slug(loader), version);
            self.log(
                install_id,
                "resolve_loader",
                60.0,
                &format!("Installing {} {version} inside private staging sandbox", loader_slug(loader)),
            )?;
            let log = {
                let coordinator = self.clone();
                let install_id = install_id.to_string();
                Arc::new(move |stage: &str, _level: LogLevel, message: &str| {
                    let _ = coordinator.log(&install_id, stage, 78.0, message);
                }) as Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>
            };
            let (loader_tx, mut loader_rx) =
                tokio::sync::mpsc::unbounded_channel::<InstallProgressEvent>();
            let launch_config = LoaderInstaller::ensure_loader_dependencies_with_catalog(
                staging_dir,
                &mc_version,
                &raw,
                &java_path,
                self.fetcher.as_ref(),
                log,
                Some(loader_tx),
                Some(self.config_store.as_ref()),
                Some(versions_svc.clone()),
            )
            .await
            .map_err(|error| format!("Loader installation failed: {error}"))?;
            let mut hit_bytes = if base_hit { base_size } else { 0 };
            let mut total_bytes = base_size;
            let mut hit_files = usize::from(base_hit && base_size > 0);
            let mut total_files = usize::from(base_size > 0);
            while let Ok(ev) = loader_rx.try_recv() {
                if ev.is_done && ev.size_bytes > 0 {
                    total_bytes += ev.size_bytes;
                    total_files += 1;
                    if ev.is_cache_hit {
                        hit_bytes += ev.size_bytes;
                        hit_files += 1;
                    }
                }
            }
            if total_bytes > 0 {
                let pct = (hit_bytes as f64 / total_bytes as f64) * 100.0;
                self.log(
                    install_id,
                    "finalize_commit",
                    90.0,
                    &format!(
                        "Cache hit summary: {} / {} ({:.1}%, {}/{} files)",
                        crate::foundation_cache::format_bytes(hit_bytes),
                        crate::foundation_cache::format_bytes(total_bytes),
                        pct,
                        hit_files,
                        total_files,
                    ),
                )?;
            }

            self.log(install_id, "finalize_commit", 92.0, "Committing verified base + loader installation atomically")?;
            crate::installer::staging::finalize_unlink_and_commit(staging_dir, &target_dir, false)
                .await
                .map_err(|e| format!("Failed to commit installation: {e}"))?;
            guard.commit();

            let default_mem = self
                .config_store
                .get("installer", "default_memory_mb")
                .await
                .ok()
                .and_then(|v| v.as_u64())
                .unwrap_or(4096) as u32;
            let mut jvm_args = vec![
                format!("-Xms{}M", default_mem / 2),
                format!("-Xmx{}M", default_mem),
            ];
            jvm_args.extend(launch_config.jvm_args_suffix.iter().cloned());

            let modpack_origin = Some(crate::instance::ModpackOriginInfo {
                provider: crate::modpack::ModpackProvider::Local,
                project_id: "vanilla".into(),
                project_name: "Minecraft Vanilla".into(),
                project_slug: Some("minecraft-vanilla".into()),
                version_id: mc_version.clone(),
                version_name: mc_version.clone(),
                icon_url: None,
                summary: Some("Official Minecraft Base Server".into()),
                website_url: Some("https://www.minecraft.net/".into()),
                file_hashes: HashMap::new(),
                disabled: true,
            });
            crate::installer::InstallResult {
                instance_id: request.instance_id.clone(),
                launch_spec: crate::installer::LaunchSpec {
                    working_dir: target_dir.clone(),
                    java_path,
                    jvm_args,
                    env: HashMap::new(),
                },
                receipt: crate::installer::InstallReceipt {
                    instance_id: request.instance_id.clone(),
                    mc_version: mc_version.clone(),
                    loader: Some(loader),
                    loader_version: Some(version),
                    server_jar_path: target_dir.join("server.jar"),
                    installed_at: format!(
                        "timestamp:{}",
                        crate::server_metadata::now_unix_secs()
                    ),
                    modpack_origin,
                },
                warnings: vec![],
            }
        } else {
            let service = self.per_job_service(install_id, rule_engine);
            let install_request = InstallRequest {
                instance_id: request.instance_id.clone(),
                instance_name: request.name.clone(),
                target_dir: target_dir.clone(),
                target: InstallTarget::Vanilla { mc_version: mc_version.clone() },
                // No force overwrite and no client-supplied JVM memory: the installer
                // default memory policy applies. EULA is written only when explicitly agreed.
                options: InstallOptions {
                    agree_eula: request.agree_eula,
                    max_memory_mb: None,
                    force_overwrite: false,
                },
            };

            self.log(install_id, "install", 20.0, "Running the installer pipeline")?;
            let (progress_tx, progress_rx) = tokio::sync::mpsc::unbounded_channel::<InstallProgressEvent>();
            let logger = {
                let coordinator = self.clone();
                let install_id = install_id.to_string();
                tokio::spawn(async move { forward_progress(coordinator, install_id, progress_rx).await })
            };
            let result = service.install_with_progress(install_request, None, Some(progress_tx)).await;
            let _ = logger.await;
            result.map_err(|error| format!("Installation failed: {error}"))?
        };

        // A base server (vanilla or a bare loader) is not a real modpack. Its
        // installer-produced origin is a synthetic placeholder, so mark it as
        // disabled and let the UI hide the modpack-version fields.
        mark_synthetic_base_origin(&mut result);

        let (stored, history) = self
            .register_durably(install_id, &request.name, result)
            .await?;
        let mut value = json!({
            "kind": request.kind,
            "mc_version": mc_version,
            "loader": loader.map(loader_slug),
            "loader_version": loader_version,
            "warnings": warnings,
            "instance_created": true,
            "installation_history": history,
        });
        value["instance"] = match serde_json::to_value(&stored) {
            Ok(instance) => instance,
            Err(_) => {
                value["instance_view_warning"] = json!("instance_created_view_unavailable");
                json!({"metadata": {"id": stored.metadata.id}})
            }
        };
        if self.log(install_id, "complete", 100.0, "Base server registered durably").is_err() {
            value["task_log_warning"] = json!("instance_created_task_log_unavailable");
        }
        Ok(value)
    }
}

/// A synthetic base-server origin (vanilla / bare loader) is a placeholder, not a
/// real modpack. Mark it so the UI can hide the bogus "整合包版本" fields while the
/// sidebar still reads mc_version/loader from the instance metadata.
fn mark_synthetic_base_origin(result: &mut crate::installer::InstallResult) {
    if let Some(origin) = result.receipt.modpack_origin.as_mut() {
        origin.disabled = true;
    }
}

/// Run bounded extraction on the blocking pool, checking cancellation between
/// entries and chunks. Structured entry/byte progress is streamed into the job
/// snapshot (throttled to at most one update per 64 entries or 100 ms) while
/// only the caller's start/completion lines are logged. Returns the final
/// (entries, bytes) so the completion line can report exact totals.
pub(super) async fn extract_with_progress(
    coordinator: Arc<Coordinator>,
    id: &str,
    archive: &Path,
    dest: &Path,
) -> Result<(usize, u64), String> {
    let cancel_coordinator = coordinator.clone();
    let cancel_id = id.to_string();
    let cancel = move || cancel_coordinator.cancelled(&cancel_id);
    let progress_coordinator = coordinator.clone();
    let progress_id = id.to_string();
    let mut last_flush = Instant::now();
    let mut last_count = 0usize;
    let mut first = true;
    let progress = move |count: usize, _bytes: u64, total: usize| {
        // Same throttle as before, but the frequent updates now go to the
        // structured `progress_detail` instead of appending a log line each time.
        if first
            || count.saturating_sub(last_count) >= 64
            || last_flush.elapsed() >= Duration::from_millis(100)
        {
            first = false;
            last_count = count;
            last_flush = Instant::now();
            let percent = 28.0 + 18.0 * (count as f64 / 20_000.0).min(1.0);
            let _ = progress_coordinator.progress_detail(
                &progress_id,
                "extraction",
                percent,
                json!({
                    "current": count as u64,
                    "total": total as u64,
                    "unit": "entries",
                    "label": "extracting",
                }),
            );
        }
    };
    let archive = archive.to_path_buf();
    let dest = dest.to_path_buf();
    let (entries, bytes) = tokio::task::spawn_blocking(move || {
        archive::extract_with_progress(&archive, &dest, &cancel, progress)
    })
    .await
    .map_err(|_| "Extraction task failed".to_string())??;
    // Final flush so the snapshot reflects the true totals even when the
    // throttled callback last fired before the last entries.
    let percent = 28.0 + 18.0 * (entries as f64 / 20_000.0).min(1.0);
    let _ = coordinator.progress_detail(
        id,
        "extraction",
        percent,
        json!({
            "current": entries as u64,
            "total": entries as u64,
            "unit": "entries",
            "label": "extracting",
        }),
    );
    Ok((entries, bytes))
}

/// Coalesced forwarding of installer progress: at most one log per stage per
/// 200 ms, with the final pending event flushed when the channel closes.
async fn forward_progress(
    coordinator: Arc<Coordinator>,
    install_id: String,
    mut rx: UnboundedReceiver<InstallProgressEvent>,
) {
    let mut last_flush: HashMap<String, Instant> = HashMap::new();
    let mut pending: HashMap<String, InstallProgressEvent> = HashMap::new();
    let mut hit_bytes: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut hit_files: usize = 0;
    let mut total_files: usize = 0;
    while let Some(event) = rx.recv().await {
        if event.is_done && event.size_bytes > 0 {
            total_bytes += event.size_bytes;
            total_files += 1;
            if event.is_cache_hit {
                hit_bytes += event.size_bytes;
                hit_files += 1;
            }
        }
        let stage = event.stage.clone();
        // Installer messages and file completions are durable audit records, not
        // high-frequency progress samples. Never coalesce them away (including
        // download failures, installer exit diagnostics and final summaries).
        if event.message.is_some() || event.is_done {
            pending.remove(&stage);
            last_flush.insert(stage, Instant::now());
            log_progress(&coordinator, &install_id, &event);
            continue;
        }
        let due = last_flush
            .get(&stage)
            .map(|instant| instant.elapsed() >= PROGRESS_FLUSH)
            .unwrap_or(true);
        if due {
            last_flush.insert(stage.clone(), Instant::now());
            pending.remove(&stage);
            log_progress(&coordinator, &install_id, &event);
        } else {
            pending.insert(stage, event);
        }
    }
    for event in pending.into_values() {
        log_progress(&coordinator, &install_id, &event);
    }
    if total_bytes > 0 {
        let pct = (hit_bytes as f64 / total_bytes as f64) * 100.0;
        let _ = coordinator.log(
            &install_id,
            "finalize_commit",
            92.0,
            &format!(
                "Cache hit summary: {} / {} ({:.1}%, {}/{} files)",
                crate::foundation_cache::format_bytes(hit_bytes),
                crate::foundation_cache::format_bytes(total_bytes),
                pct,
                hit_files,
                total_files,
            ),
        );
    }
}

fn log_progress(coordinator: &Coordinator, install_id: &str, event: &InstallProgressEvent) {
    let message = if let Some(message) = &event.message {
        message.clone()
    } else if event.total > 0 {
        format!(
            "[{}/{}] {} ({}{})",
            event.current,
            event.total,
            event.resource_name,
            crate::foundation_cache::format_bytes(event.size_bytes),
            if event.is_cache_hit { ", cache hit" } else { "" }
        )
    } else {
        format!("{}", event.resource_name)
    };
    let fraction = if event.total > 0 {
        (event.current.min(event.total) as f64 / event.total as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let _ = coordinator.log(install_id, &event.stage, 20.0 + 65.0 * fraction, &message);
}

/// JVM rule engine that pins resolution to the Mojang-declared major while
/// preserving strict legacy bounds (for example Forge on Java 8).
struct OfficialJavaRuleEngine {
    mc_version: String,
    official_major: u32,
    inner: DefaultJvmRuleEngine,
}

impl OfficialJavaRuleEngine {
    fn new(mc_version: String, official_major: u32) -> Self {
        Self { mc_version, official_major, inner: DefaultJvmRuleEngine::new() }
    }
}

impl JvmRuleEngine for OfficialJavaRuleEngine {
    fn resolve_requirement(
        &self,
        mc_version: &str,
        loader: Option<ModLoaderType>,
    ) -> Result<JvmRequirement, JvmError> {
        let mut requirement = self.inner.resolve_requirement(mc_version, loader)?;
        if mc_version == self.mc_version {
            requirement.recommended_major = self.official_major;
            requirement.min_major = self.official_major;
            let strict_legacy_bound = !requirement.allow_higher_compatible && requirement.max_major.is_some();
            if !strict_legacy_bound {
                // Loosen a non-strict upper bound that would otherwise exclude the
                // official major (e.g. default 21 for a Mojang-declared 25).
                requirement.max_major = None;
                requirement.allow_higher_compatible = true;
            }
            requirement.explanation = format!(
                "{} (official Mojang javaVersion={})",
                requirement.explanation, self.official_major
            );
        }
        Ok(requirement)
    }
}

pub(super) async fn resolve_java_major(
    http: &reqwest::Client,
    manifest_url: &str,
    mc_version: &str,
    loader: Option<ModLoaderType>,
) -> Result<(u32, String), String> {
    if let Some(major) = fetch_mojang_java(http, manifest_url, mc_version).await {
        return Ok((major, "mojang".to_string()));
    }
    match DefaultJvmRuleEngine::new().resolve_requirement(mc_version, loader) {
        Ok(requirement) if (8..=100).contains(&requirement.recommended_major) => {
            Ok((requirement.recommended_major, "rule_fallback".to_string()))
        }
        // Never fabricate a Java version: an unrecognized Minecraft version or an
        // inapplicable rule must surface an explicit, honest analysis failure.
        _ => Err(format!(
            "Cannot determine the required Java version for Minecraft '{mc_version}': no Mojang javaVersion is available and no built-in rule applies"
        )),
    }
}

/// Best-effort Mojang lookup. Old releases that predate `javaVersion` return
/// `None` and are resolved by the built-in rule engine with an explicit annotation.
async fn fetch_mojang_java(http: &reqwest::Client, manifest_url: &str, mc_version: &str) -> Option<u32> {
    let manifest = http.get(manifest_url).send().await.ok()?;
    if !manifest.status().is_success() {
        return None;
    }
    let manifest: Value = manifest.json().await.ok()?;
    let detail_url = manifest
        .get("versions")?
        .as_array()?
        .iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(mc_version))?
        .get("url")?
        .as_str()?
        .to_string();
    let detail = http.get(detail_url).send().await.ok()?;
    if !detail.status().is_success() {
        return None;
    }
    let detail: Value = detail.json().await.ok()?;
    java_major_from_json(&detail)
}

pub fn java_major_from_json(value: &Value) -> Option<u32> {
    let major = value
        .pointer("/javaVersion/majorVersion")
        .and_then(Value::as_u64)?;
    // Checked u64 -> u32 conversion plus a sane official range; out-of-range
    // values are treated as absent rather than guessed.
    u32::try_from(major).ok().filter(|major| (8..=100).contains(major))
}

async fn match_source(
    store: Option<&dyn crate::config::ConfigStore>,
    fetcher: &dyn ArtifactFetcher,
    http: &reqwest::Client,
    parsed: &Parsed,
    archive: &Path,
) -> SourceMatch {
    if parsed.format == "modrinth" {
        match_source_modrinth(store, http, parsed, archive).await
    } else {
        match_source_curseforge(fetcher, parsed, archive).await
    }
}

async fn whole_archive_hash(archive: &Path, algo: ShaAlgo) -> Result<String, String> {
    let archive = archive.to_path_buf();
    tokio::task::spawn_blocking(move || archive::sha_hex(&archive, algo))
        .await
        .map_err(|_| "Archive hashing task failed".to_string())?
}

/// Modrinth: hash the whole archive with SHA-512, then resolve `/version_file`.
async fn match_source_modrinth(
    store: Option<&dyn crate::config::ConfigStore>,
    http: &reqwest::Client,
    parsed: &Parsed,
    archive: &Path,
) -> SourceMatch {
    let sha512 = match whole_archive_hash(archive, ShaAlgo::Sha512).await {
        Ok(hash) => hash,
        Err(error) => {
            return SourceMatch {
                source: None,
                origin: None,
                resource: None,
                warnings: vec![format!("Could not hash the archive for Modrinth matching: {error}")],
            }
        }
    };
    let api = sources::MR.base(store).await;
    let user_agent = sources::UA.read(store).await;
    let lookup = format!("{api}/version_file/{sha512}?algorithm=sha512");
    let response = match http.get(&lookup).header("User-Agent", &user_agent).send().await {
        Ok(response) => response,
        Err(error) => {
            return SourceMatch {
                source: None,
                origin: None,
                resource: None,
                warnings: vec![format!("Modrinth source matching unavailable: {error}")],
            }
        }
    };
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return SourceMatch {
            source: None,
            origin: None,
            resource: None,
            warnings: vec![
                "Archive SHA-512 is not published on Modrinth; source left unverified (local import)".into(),
            ],
        };
    }
    if !response.status().is_success() {
        return SourceMatch {
            source: None,
            origin: None,
            resource: None,
            warnings: vec![format!(
                "Modrinth source matching returned status {}",
                response.status()
            )],
        };
    }
    let version: Value = match response.json().await {
        Ok(value) => value,
        Err(error) => {
            return SourceMatch {
                source: None,
                origin: None,
                resource: None,
                warnings: vec![format!("Modrinth version_file response was malformed: {error}")],
            }
        }
    };
    let Some(project_id) = version.get("project_id").and_then(Value::as_str) else {
        return SourceMatch {
            source: None,
            origin: None,
            resource: None,
            warnings: vec!["Modrinth version_file response had no project_id".into()],
        };
    };
    let version_id = version
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    // Prefer the human-readable release name; the version_number is kept separately
    // because the frontend displays the name.
    let version_name = version
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| version.get("version_number").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let version_number = version
        .get("version_number")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let mut project_name = String::new();
    let mut icon_url = None;
    let mut slug = None;
    let mut summary = None;
    if let Ok(project) = http
        .get(format!("{api}/project/{project_id}"))
        .header("User-Agent", &user_agent)
        .send()
        .await
    {
        if project.status().is_success() {
            if let Ok(project) = project.json::<Value>().await {
                project_name = project
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                icon_url = project.get("icon_url").and_then(Value::as_str).map(str::to_string);
                slug = project.get("slug").and_then(Value::as_str).map(str::to_string);
                summary = project
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
        }
    }
    let website_url = slug
        .as_ref()
        .map(|slug| format!("https://modrinth.com/modpack/{slug}"));
    let mut file_hashes = HashMap::new();
    file_hashes.insert("sha512".to_string(), sha512);
    let origin = ModpackOriginInfo {
        provider: ModpackProvider::Modrinth,
        project_id: project_id.to_string(),
        project_name,
        project_slug: slug,
        version_id,
        version_name,
        icon_url,
        summary,
        website_url,
        file_hashes,
        disabled: false,
    };
    // Resource identity for a local Modrinth upload: the release is the version
    // and the installed bytes are the uploaded archive (primary file).
    let primary = version
        .get("files")
        .and_then(Value::as_array)
        .and_then(|files| {
            files
                .iter()
                .find(|file| file.get("primary").and_then(Value::as_bool).unwrap_or(false))
                .or_else(|| files.first())
        });
    let installed_ref = FileRef {
        file_id: origin.version_id.clone(),
        filename: primary
            .and_then(|file| file.get("filename"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| parsed.name.clone())
            .unwrap_or_else(|| "archive.mrpack".to_string()),
        sha1: primary
            .and_then(|file| file.pointer("/hashes/sha1"))
            .and_then(Value::as_str)
            .map(str::to_string),
        server_pack: false,
        download_url: None,
    };
    let resource = resource_json(
        &installed_ref,
        &origin.version_id,
        None,
        "client_manifest",
        "archive_manifest",
    );
    let mut source = origin_to_source(&origin, "sha512", (!version_number.is_empty()).then_some(version_number.as_str()));
    source["selected_release_id"] = json!(origin.version_id);
    source["installed_file_id"] = json!(installed_ref.file_id);
    SourceMatch {
        source: Some(source),
        origin: Some(origin),
        resource: Some(resource),
        warnings: Vec::new(),
    }
}

/// CurseForge: search by the manifest name, then require a published SHA-1 match.
/// Name-only candidates are never treated as verified.
async fn match_source_curseforge(
    fetcher: &dyn ArtifactFetcher,
    parsed: &Parsed,
    archive: &Path,
) -> SourceMatch {
    let Some(manifest_name) = parsed
        .name
        .as_ref()
        .filter(|name| !name.trim().is_empty())
        .cloned()
    else {
        return SourceMatch { source: None, origin: None, resource: None, warnings: vec![] };
    };
    let sha1 = match whole_archive_hash(archive, ShaAlgo::Sha1).await {
        Ok(hash) => hash,
        Err(error) => {
            return SourceMatch {
                source: None,
                origin: None,
                resource: None,
                warnings: vec![format!("Could not hash the archive for CurseForge matching: {error}")],
            }
        }
    };
    let query = ModpackSearchQuery {
        keyword: Some(manifest_name.clone()),
        provider: Some(ModpackProvider::CurseForge),
        limit: 10,
        ..Default::default()
    };
    let search = match fetcher.search_modpacks(&query).await {
        Ok(search) => search,
        Err(error) => {
            return SourceMatch {
                source: None,
                origin: None,
                resource: None,
                warnings: vec![format!("CurseForge source matching unavailable: {error}")],
            }
        }
    };
    for hit in search.hits.iter().take(10) {
        let Ok(mod_id) = hit.raw_id.parse::<u64>() else {
            continue;
        };
        let Ok(files) = fetcher.resolve_curseforge_mod_files(mod_id).await else {
            continue;
        };
        for file in files {
            let Some(candidate) = file.sha1.clone() else {
                continue;
            };
            if !candidate.eq_ignore_ascii_case(&sha1) {
                continue;
            }
            // The uploaded bytes matched this file. Apply the same server-first
            // policy as remote: prefer a downloadable linked server pack, fall
            // back to the default client file with an explicit reason/warning
            // when the server file is restricted or missing.
            let uploaded_file_id = file.id.to_string();
            let (preferred, server_pack, selection_reason, selection_warnings) =
                if file.is_server_pack {
                    (file.clone(), true, "standalone_server_pack".to_string(), Vec::new())
                } else if let Some(companion_id) = file.server_pack_file_id {
                    let companions = fetcher
                        .resolve_curseforge_files(&[companion_id])
                        .await
                        .unwrap_or_default();
                    match companions
                        .into_iter()
                        .find(|companion| companion.id == companion_id && companion.mod_id == mod_id)
                    {
                        Some(companion) if companion.download_url.is_some() => {
                            (companion, true, "linked_server_pack".to_string(), Vec::new())
                        }
                        Some(_) => (
                            file.clone(),
                            false,
                            "linked_server_pack_restricted".to_string(),
                            vec!["服务端文件不可用，使用默认包构建".to_string()],
                        ),
                        None => (
                            file.clone(),
                            false,
                            "linked_server_pack_missing".to_string(),
                            vec!["服务端文件不可用，使用默认包构建".to_string()],
                        ),
                    }
                } else {
                    (file.clone(), false, "client_manifest".to_string(), Vec::new())
                };
            let version_name = if file.display_name.trim().is_empty() {
                file.file_name.clone()
            } else {
                file.display_name.clone()
            };
            let mut file_hashes = HashMap::new();
            file_hashes.insert("sha1".to_string(), candidate);
            let origin = ModpackOriginInfo {
                provider: ModpackProvider::CurseForge,
                project_id: mod_id.to_string(),
                project_name: hit.name.clone(),
                project_slug: Some(hit.slug.clone()),
                version_id: file.id.to_string(),
                version_name,
                icon_url: hit.icon_url.clone(),
                summary: Some(hit.summary.clone()),
                website_url: Some(format!(
                    "https://www.curseforge.com/minecraft/modpacks/{}",
                    hit.slug
                )),
                file_hashes,
                disabled: false,
            };
            let installed_ref = FileRef {
                file_id: preferred.id.to_string(),
                filename: preferred.file_name.clone(),
                sha1: preferred.sha1.clone(),
                server_pack,
                download_url: preferred.download_url.clone(),
            };
            let resource = resource_json(
                &installed_ref,
                &uploaded_file_id,
                Some(&uploaded_file_id),
                &selection_reason,
                "archive_manifest",
            );
            let mut source = origin_to_source(&origin, "sha1", Some(origin.version_name.as_str()));
            source["uploaded_file_id"] = json!(uploaded_file_id);
            source["selected_release_id"] = json!(origin.version_id);
            source["installed_file_id"] = json!(installed_ref.file_id);
            return SourceMatch {
                source: Some(source),
                origin: Some(origin),
                resource: Some(resource),
                warnings: selection_warnings,
            };
        }
    }
    SourceMatch {
        source: None,
        origin: None,
        resource: None,
        warnings: vec![
            "No published CurseForge file SHA-1 matched this archive; source left unverified (local import)"
                .into(),
        ],
    }
}

fn origin_to_source(origin: &ModpackOriginInfo, match_kind: &str, version_number: Option<&str>) -> Value {
    json!({
        "provider": provider_str(origin.provider),
        "project_id": origin.project_id,
        "version_id": origin.version_id,
        "name": origin.project_name,
        "version_name": origin.version_name,
        "version_number": version_number,
        "slug": origin.project_slug,
        "icon_url": origin.icon_url,
        "website_url": origin.website_url,
        "summary": origin.summary,
        "verified": true,
        "match": match_kind,
    })
}

fn provider_str(provider: ModpackProvider) -> &'static str {
    match provider {
        ModpackProvider::CurseForge => "curseforge",
        ModpackProvider::Modrinth => "modrinth",
        ModpackProvider::Local => "local",
    }
}

/// Normalize an uploaded filename into a conservative provider search keyword.
fn normalize_filename_hint(name: &str) -> String {
    let stem = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let stem = stem
        .strip_suffix(".zip")
        .or_else(|| stem.strip_suffix(".mrpack"))
        .unwrap_or(stem);
    stem.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Convert a serialized loader value (`fabric`/`forge`/`neoforge`/`quilt`) into
/// the installer's `ModLoaderType`; unknown or null yields `None`.
fn loader_from_value(value: &Value) -> Option<ModLoaderType> {
    match value.as_str()?.to_ascii_lowercase().as_str() {
        "fabric" => Some(ModLoaderType::Fabric),
        "forge" => Some(ModLoaderType::Forge),
        "neoforge" => Some(ModLoaderType::NeoForge),
        "quilt" => Some(ModLoaderType::Quilt),
        _ => None,
    }
}

/// Normalize a loader version value; null/empty becomes `None`.
fn loader_version_from_value(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|version| !version.is_empty())
        .map(str::to_string)
}

fn slug_fallback(name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let stem = stem.trim_matches('-').chars().take(39).collect::<String>();
    if stem.is_empty() {
        "instance".to_string()
    } else {
        stem
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetcher::{CurseForgeFileMeta, MockModpackFetcher};
    use crate::modpack::{ModpackSearchResult, ModpackSummary};

    fn base_install_result(disabled: bool) -> crate::installer::InstallResult {
        crate::installer::InstallResult {
            instance_id: "base".into(),
            launch_spec: crate::installer::types::LaunchSpec {
                java_path: "/java/bin/java".into(),
                working_dir: "/instance".into(),
                jvm_args: vec!["-jar".into(), "server.jar".into()],
                env: HashMap::new(),
            },
            receipt: crate::installer::types::InstallReceipt {
                instance_id: "base".into(),
                mc_version: "1.20.1".into(),
                loader: None,
                loader_version: None,
                server_jar_path: "/instance/server.jar".into(),
                installed_at: "2026-01-01T00:00:00Z".into(),
                modpack_origin: Some(ModpackOriginInfo {
                    provider: ModpackProvider::Local,
                    project_id: "vanilla".into(),
                    project_name: "Minecraft Vanilla".into(),
                    project_slug: Some("minecraft-vanilla".into()),
                    version_id: "1.20.1".into(),
                    version_name: "1.20.1".into(),
                    icon_url: None,
                    summary: Some("Official Minecraft Vanilla Server".into()),
                    website_url: Some("https://www.minecraft.net/".into()),
                    file_hashes: HashMap::new(),
                    disabled,
                }),
            },
            warnings: vec![],
        }
    }

    #[tokio::test]
    async fn duplicate_registration_never_binds_existing_instance_or_deletes_tree() {
        let harness = super::super::tests::base_harness().await;
        let state = &harness.coordinator;
        let first = state.create("user:test".into(), "installation", json!({})).unwrap();
        let request = BaseInstallInput { kind: "vanilla".into(), mc_version: "1.20.4".into(), loader_version: None, name: "Existing".into(), instance_id: "existing".into(), agree_eula: true };
        let result = state.run_base_install(first["id"].as_str().unwrap(), request, None, None).await.unwrap();
        let committed: StoredInstance = serde_json::from_value(result["instance"].clone()).unwrap();
        let mut duplicate = base_install_result(true);
        duplicate.instance_id = "existing".into();
        duplicate.launch_spec = committed.metadata.launch_spec.clone();
        duplicate.receipt.instance_id = "existing".into();
        duplicate.receipt.mc_version = "1.20.4".into();
        duplicate.receipt.server_jar_path = committed.metadata.instance_dir.join("server.jar");
        let second = state.create("user:test".into(), "installation", json!({})).unwrap();
        let second_id = second["id"].as_str().unwrap();
        let error = state.register_durably(second_id, "Duplicate", duplicate).await.unwrap_err();
        assert!(error.contains("not confirmed"));
        assert!(committed.metadata.instance_dir.join("server.jar").is_file());
        let rows = state.app.operations(crate::application::OperationQuery::default()).await.unwrap().items;
        assert_eq!(rows.iter().filter(|row| row.kind == "installation").count(), 1);
        assert!(!rows.iter().any(|row| row.source_id == second_id));
    }

    #[test]
    fn synthetic_base_server_origin_is_marked_disabled() {
        let mut result = base_install_result(false);
        mark_synthetic_base_origin(&mut result);
        assert!(result.receipt.modpack_origin.unwrap().disabled);
    }

    #[test]
    fn java_major_reads_mojang_java_version() {
        let declared = json!({"javaVersion": {"majorVersion": 21}});
        assert_eq!(java_major_from_json(&declared), Some(21));
        // Old releases without javaVersion fall back to rules, not a guess.
        let legacy = json!({"id": "1.12.2"});
        assert_eq!(java_major_from_json(&legacy), None);
        // Out-of-range or overflowing values are never accepted.
        assert_eq!(java_major_from_json(&json!({"javaVersion": {"majorVersion": 7}})), None);
        assert_eq!(java_major_from_json(&json!({"javaVersion": {"majorVersion": 200}})), None);
        assert_eq!(
            java_major_from_json(&json!({"javaVersion": {"majorVersion": 4294967296u64}})),
            None
        );
    }

    #[test]
    fn source_version_number_is_distinct_from_archive_version() {
        // A verified provider release exposes the version the user selected, so the
        // archive's own (sometimes stale) `versionId` never overwrites it.
        let origin = ModpackOriginInfo {
            provider: ModpackProvider::Modrinth,
            project_id: "shFhR8Vx".into(),
            project_name: "Better MC [FABRIC] - BMC2".into(),
            project_slug: Some("better-mc-fabric-bmc2".into()),
            version_id: "M5BnAIQy".into(),
            version_name: "Better MC [FABRIC] - BMC2 v40".into(),
            icon_url: None,
            summary: None,
            website_url: None,
            file_hashes: HashMap::new(),
            disabled: false,
        };
        let source = origin_to_source(&origin, "provider_download", Some("v40"));
        assert_eq!(source["version_number"], "v40");
        assert_eq!(source["version_id"], "M5BnAIQy");
        // An unmatched import carries no provider release version.
        let none = origin_to_source(&origin, "sha512", None);
        assert!(none["version_number"].is_null());
    }

    #[test]
    fn official_rule_engine_pins_declared_major() {
        let engine = OfficialJavaRuleEngine::new("26.3".into(), 25);
        let requirement = engine.resolve_requirement("26.3", None).unwrap();
        assert_eq!(requirement.recommended_major, 25);
        assert_eq!(requirement.min_major, 25);
        assert_eq!(requirement.max_major, None);

        // Strict legacy bounds are preserved for other versions.
        let legacy = engine.resolve_requirement("1.12.2", Some(ModLoaderType::Forge)).unwrap();
        assert_eq!(legacy.recommended_major, 8);
        assert_eq!(legacy.max_major, Some(8));
    }

    #[test]
    fn slug_fallback_is_bounded_and_safe() {
        assert_eq!(slug_fallback("All The Mods 9!"), "all-the-mods-9");
        assert_eq!(slug_fallback("   "), "instance");
        assert!(slug_fallback(&"x".repeat(200)).len() <= 39);
    }

    fn summary_hit(raw_id: &str, name: &str, slug: &str) -> ModpackSummary {
        ModpackSummary {
            id: format!("curseforge:{raw_id}"),
            provider: ModpackProvider::CurseForge,
            raw_id: raw_id.into(),
            slug: slug.into(),
            name: name.into(),
            summary: "summary".into(),
            icon_url: Some("https://example.test/icon".into()),
            banner_url: None,
            authors: vec![],
            download_count: 0,
            follows_count: None,
            categories: vec![],
            game_versions: vec![],
            loaders: vec![],
            updated_at: String::new(),
        }
    }

    fn parsed_cf(name: &str) -> Parsed {
        Parsed {
            format: "curseforge",
            layout: "curseforge_manifest",
            name: Some(name.into()),
            pack_version: None,
            mc_version: "1.20.1".into(),
            loader: Some(ModLoaderType::Forge),
            loader_version: None,
            mod_count: 1,
            dependencies: vec![],
            warnings: vec![],
        }
    }

    #[tokio::test]
    async fn curseforge_source_requires_published_hash_match() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("archive.zip");
        std::fs::write(&archive, b"curseforge-archive-bytes").unwrap();
        let sha1 = archive::sha_hex(&archive, ShaAlgo::Sha1).unwrap();

        let fetcher = MockModpackFetcher::new();
        fetcher
            .set_search_result(ModpackSearchResult {
                total: 1,
                offset: 0,
                limit: 10,
                hits: vec![summary_hit("447101", "A Test Pack", "a-test-pack")],
            })
            .await;
        fetcher
            .register_curseforge_file(CurseForgeFileMeta {
                id: 4423112,
                mod_id: 447101,
                display_name: "A Test Pack 2.1.0".into(),
                file_name: "a-test-pack.zip".into(),
                download_url: Some("https://edge.forgecdn.net/files/1/2/pack.zip".into()),
                is_server_pack: false,
                server_pack_file_id: None,
                sha1: Some(sha1.clone()),
                size_bytes: 10,
                game_versions: vec![],
                published_at: String::new(),
                download_count: 0,
                release_type: 1,
            })
            .await;

        let client = reqwest::Client::new();
        let matched = match_source(None, &fetcher, &client, &parsed_cf("A Test Pack"), &archive).await;
        let source = matched.source.expect("hash match must verify the source");
        assert_eq!(source["verified"], true);
        assert_eq!(source["match"], "sha1");
        assert_eq!(source["project_id"], "447101");
        assert!(matched.origin.is_some());

        // A different archive never verifies on name alone.
        let other = temp.path().join("other.zip");
        std::fs::write(&other, b"different-bytes").unwrap();
        let unmatched = match_source(None, &fetcher, &client, &parsed_cf("A Test Pack"), &other).await;
        assert!(unmatched.source.is_none());
        assert!(unmatched
            .warnings
            .iter()
            .any(|warning| warning.contains("unverified")));
    }

    #[tokio::test]
    async fn local_curseforge_match_prefers_server_resource() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("archive.zip");
        std::fs::write(&archive, b"uploaded-client-bytes").unwrap();
        let client_sha1 = archive::sha_hex(&archive, ShaAlgo::Sha1).unwrap();

        let fetcher = MockModpackFetcher::new();
        fetcher
            .set_search_result(ModpackSearchResult {
                total: 1,
                offset: 0,
                limit: 10,
                hits: vec![summary_hit("681792", "Create: Astral", "create-astral")],
            })
            .await;
        // Client release 8718266 links server 8718267.
        fetcher
            .register_curseforge_file(CurseForgeFileMeta {
                id: 8718266,
                mod_id: 681792,
                display_name: "2.1.5b".into(),
                file_name: "Create-Astral-2.1.5b.zip".into(),
                download_url: Some("https://edge.forgecdn.net/files/8718/266/c.zip".into()),
                is_server_pack: false,
                server_pack_file_id: Some(8718267),
                sha1: Some(client_sha1),
                size_bytes: 1,
                game_versions: vec![],
                published_at: String::new(),
                download_count: 0,
                release_type: 1,
            })
            .await;
        fetcher
            .register_curseforge_file(CurseForgeFileMeta {
                id: 8718267,
                mod_id: 681792,
                display_name: String::new(),
                file_name: "Create-Astral-Server-v2.1.5b.zip".into(),
                download_url: Some("https://edge.forgecdn.net/files/8718/267/s.zip".into()),
                is_server_pack: true,
                server_pack_file_id: None,
                sha1: Some("server-sha1".into()),
                size_bytes: 1,
                game_versions: vec![],
                published_at: String::new(),
                download_count: 0,
                release_type: 1,
            })
            .await;

        let client = reqwest::Client::new();
        let matched = match_source(None, &fetcher, &client, &parsed_cf("Create: Astral"), &archive).await;
        let source = matched.source.expect("exact hash match must verify");
        assert_eq!(source["uploaded_file_id"], "8718266");
        assert_eq!(source["selected_release_id"], "8718266");
        assert_eq!(source["installed_file_id"], "8718267");
        let resource = matched.resource.expect("resource metadata");
        assert_eq!(resource["server_pack"], true);
        assert_eq!(resource["role"], "server");
        assert_eq!(resource["selection_reason"], "linked_server_pack");
        assert_eq!(resource["uploaded_file_id"], "8718266");
        assert_eq!(resource["selected_release_id"], "8718266");
        assert_eq!(resource["installed"]["file_id"], "8718267");
        assert_eq!(resource["installed"]["role"], "server");
    }

    #[test]
    fn loader_value_conversion_is_strict() {
        assert_eq!(loader_from_value(&json!("fabric")), Some(ModLoaderType::Fabric));
        assert_eq!(loader_from_value(&json!("NeoForge")), Some(ModLoaderType::NeoForge));
        assert_eq!(loader_from_value(&json!("quilt")), Some(ModLoaderType::Quilt));
        assert_eq!(loader_from_value(&json!(null)), None);
        assert_eq!(loader_from_value(&json!("unknown")), None);
        assert_eq!(loader_version_from_value(&json!("0.19.3")), Some("0.19.3".into()));
        assert_eq!(loader_version_from_value(&json!(null)), None);
        assert_eq!(loader_version_from_value(&json!("  ")), None);
    }

    #[test]
    fn filename_hint_is_normalized_conservatively() {
        assert_eq!(
            normalize_filename_hint("Create-Astral-Server-v2.1.5b.zip"),
            "Create Astral Server v2 1 5b"
        );
        assert_eq!(normalize_filename_hint("pack.mrpack"), "pack");
    }
}
