use super::{mapping::*, *};

const VERSION_ITEM_BUDGET: usize = 5000;

impl Catalog {
    pub async fn capabilities(&self, provider: Provider) -> Value {
        let mr = provider == Provider::Mr;
        let mut fields: Vec<_> = query::COMMON.iter()
            .chain(if mr { query::MR } else { query::CF }).copied().collect();
        fields.retain(|field| *field != "provider");
        let mut sorts = vec![json!({"id":"default","label":"平台默认"})];
        if mr {
            sorts.extend(query::MR_SORTS.iter().map(|(id, label)| json!({"id":id,"label":label})));
        } else {
            sorts.extend(query::CF_SORTS.iter().map(|(id, _, label)| json!({"id":id,"label":label})));
        }
        let available = self.available(provider).await;
        json!({
            "provider": provider.name(), "available": available,
            "unavailable_reason": if available { None } else { Some("curseforge_key_not_configured") },
            "supported_fields": fields, "sorts": sorts, "loaders": loader_options(provider),
            "limits": {
                "limit":50, "offset_window":if mr { None } else { Some(10000) },
                "category_count":10, "game_version_count":if mr {16} else {4}, "loader_count":5
            },
            "loader_requires_game_version": !mr,
            "category_modes": if mr { json!(["any","all"]) } else { json!(["all"]) },
            "multi_value_semantics": if mr {
                "categories: category_mode any=OR/all=AND; game_versions/loaders: OR; groups: inner OR, outer AND; dimensions: AND"
            } else {
                "categories: AND; game_versions: OR; loaders: OR; dimensions: AND. Verified with authorized read-only representative queries; platform-native search semantics."
            },
            "group_fields": if mr {
                json!(["category","loader","game_version","environment","open_source","license","author","disclosure","project_id"])
            } else { json!([]) },
            "warnings": [
                "仅搜索浏览；无下载或安装。项目标签是跨版本聚合，不保证同一版本的 MC/Loader 或服务端兼容。",
                "Quilt/Cauldron/LiteLoader 仅供浏览，不提供运行时安装。",
                "CF 类别多选为 AND；版本与 Loader 多选为 OR，已授权只读抽样验证。gameVersions 上限 4 依文档上下文；平台返回 10000 时不代表真实全部总数。"
            ]
        })
    }

    async fn categories(&self, provider: Provider) -> Result<Vec<Value>> {
        if provider == Provider::Mr {
            let raw = self.get(provider, "/tag/category", &[], true).await?;
            return Ok(array(&raw)?.iter().filter(|value| value["project_type"] == "mod")
                .map(|value| json!({"id":value["name"],"name":value["name"],"parent_id":null}))
                .collect());
        }
        // Protocol constants, verified by the authorized class dictionary.
        // Search without a category does not depend on dictionary availability.
        let classes = self.get(provider, "/categories", &[
            ("gameId".into(), "432".into()), ("classesOnly".into(), "true".into()),
        ], true).await?;
        if !array(&classes["data"])?.iter().any(|value| value["id"] == 6 && value["slug"] == "mc-mods") {
            return Err(Error {
                status: StatusCode::BAD_GATEWAY,
                message: "curseforge_mod_class_contract_changed", retry: None,
            });
        }
        let raw = self.get(provider, "/categories", &[
            ("gameId".into(), "432".into()), ("classId".into(), "6".into()),
        ], true).await?;
        Ok(array(&raw["data"])?.iter()
            .filter(|value| value["classId"] == 6 || value["parentCategoryId"] == 6)
            .map(|value| json!({
                "id":string_id(&value["id"]), "name":value["name"],
                "parent_id":string_id(&value["parentCategoryId"])
            })).collect())
    }

    async fn game_versions(&self, provider: Provider) -> Result<Vec<Value>> {
        let mr = provider == Provider::Mr;
        let raw = self.get(provider, if mr { "/tag/game_version" } else { "/minecraft/version" }, &[], true).await?;
        let data = if mr { &raw } else { &raw["data"] };
        array(data)?.iter().map(|value| {
            // CurseForge /minecraft/version uses versionString, not gameVersionString.
            let id = value[if mr { "version" } else { "versionString" }].as_str()
                .ok_or_else(Error::upstream)?;
            // Explicit projection: never leak jarDownloadUrl or jsonDownloadUrl.
            Ok(json!({"id":id,"name":id}))
        }).collect()
    }

    pub async fn filters(&self, provider: Provider) -> Result<Value> {
        if !self.available(provider).await {
            return Err(Error::unavailable());
        }
        let mut errors = Vec::new();
        let categories = dictionary_result("categories", self.categories(provider).await, &mut errors);
        let game_versions = dictionary_result("game_versions", self.game_versions(provider).await, &mut errors);
        let licenses = if provider == Provider::Mr {
            let result = self.get(provider, "/tag/license", &[], true).await.and_then(|raw| {
                Ok(array(&raw)?.iter().map(|value| json!({"id":value["short"],"name":value["name"]})).collect())
            });
            dictionary_result("licenses", result, &mut errors)
        } else {
            vec![]
        };
        Ok(json!({
            "provider": provider.name(), "categories": categories, "game_versions": game_versions,
            "loaders": loader_options(provider),
            "environments": if provider == Provider::Mr {
                query::ENVIRONMENTS.iter().map(|id| json!({"id":id,"label":id})).collect::<Vec<_>>()
            } else { vec![] },
            "licenses": licenses,
            "disclosures": if provider == Provider::Mr {
                query::DISCLOSURES.iter().map(|(id,label)| json!({"id":id,"label":label})).collect::<Vec<_>>()
            } else { vec![] },
            "disclosures_input":"official enum allowlist",
            "dictionary_errors":errors, "game_versions_source":provider.name()
        }))
    }

    pub async fn search(&self, params: BTreeMap<String, String>) -> Result<Value> {
        let parsed = query::Search::parse(&params)?;
        let provider = parsed.provider;
        let selected: Vec<_> = parsed.categories.iter().map(String::as_str)
            .chain(parsed.groups.iter().flatten().filter(|term| term.field == "category")
                .map(|term| term.value.as_str())).collect();
        if !selected.is_empty() {
            let categories = self.categories(provider).await?;
            for category in selected {
                if !categories.iter().any(|value| value["id"].as_str() == Some(category)) {
                    return Err(Error::bad("category_not_in_provider_mod_dictionary"));
                }
            }
        }
        let data = self.get(provider, if provider == Provider::Mr { "/search" } else { "/mods/search" }, &parsed.upstream, false).await?;
        let (raw, total) = if provider == Provider::Mr {
            (&data["hits"], data["total_hits"].as_u64())
        } else {
            (&data["data"], data["pagination"]["totalCount"].as_u64())
        };
        let raw = array(raw)?;
        if raw.len() > parsed.limit {
            return Err(Error::upstream());
        }
        let hits = raw.iter().map(|value| self.hit(provider, value)).collect::<Result<Vec<_>>>()?;
        Ok(json!({
            "provider":provider.name(), "applied_filters":params,
            "pagination":pagination(provider, parsed.offset, parsed.limit, hits.len(), total), "hits":hits
        }))
    }

    async fn project(&self, provider: Provider, id: &str) -> Result<Value> {
        query::id(provider, id)?;
        let kind = if provider == Provider::Mr { "project" } else { "mods" };
        let raw = self.get(provider, &format!("/{kind}/{id}"), &[], false).await?;
        let value = if provider == Provider::Mr { raw } else { raw["data"].clone() };
        let valid = if provider == Provider::Mr {
            value["project_type"] == "mod" && value["id"] == id
        } else {
            value["classId"] == 6 && value["gameId"] == 432 && string_id(&value["id"]) == id
        };
        if !valid {
            return Err(Error::missing());
        }
        Ok(value)
    }

    pub async fn detail(&self, provider: Provider, id: &str) -> Result<Value> {
        let raw = self.project(provider, id).await?;
        let mut detail = self.hit(provider, &raw)?;
        detail["provider"] = json!(provider.name());
        detail["description_format"] = json!(if provider == Provider::Mr { "markdown" } else { "html" });
        if provider == Provider::Mr {
            detail["description"] = raw["body"].clone();
            detail["website_url"] = json!(format!("https://modrinth.com/mod/{id}"));
            // One team request on detail only; never per search card.
            if let Some(team) = raw["team"].as_str().filter(|team| query::id(Provider::Mr, team).is_ok()) {
                let members = self.get(provider, &format!("/team/{team}/members"), &[], false).await?;
                detail["authors"] = json!(array(&members)?.iter().map(|member| json!({
                    "id":member["user"]["id"], "name":member["user"]["username"]
                })).collect::<Vec<_>>());
            }
        } else {
            let description = self.get(provider, &format!("/mods/{id}/description"), &[], false).await?;
            detail["description"] = description["data"].clone();
            detail["website_url"] = raw["slug"].as_str().filter(|slug| query::token(slug))
                .map(|slug| json!(format!("https://www.curseforge.com/minecraft/mc-mods/{slug}")))
                .unwrap_or(Value::Null);
        }
        Ok(detail)
    }

    pub async fn versions(&self, provider: Provider, id: &str, params: BTreeMap<String, String>) -> Result<Value> {
        query::keys(&params, &["game_version", "loader", "offset", "limit"])?;
        let (offset, limit) = query::page(&params, provider)?;
        let game = params.get("game_version").map(String::as_str);
        let loader = params.get("loader").map(String::as_str);
        if game.is_some_and(|game| !query::token(game))
            || loader.is_some_and(|loader| !query::LOADERS.iter().any(|(id, _)| *id == loader)
                || (provider == Provider::Mr && loader == "cauldron"))
        {
            return Err(Error::bad("invalid_version_filter"));
        }
        if provider == Provider::Cf && loader.is_some() && game.is_none() {
            return Err(Error::bad("loader_requires_game_version"));
        }
        self.project(provider, id).await?;
        let mut args = Vec::new();
        let truncated;
        let mut accessible_count = 0;
        let (items, total) = if provider == Provider::Mr {
            if let Some(game) = game { args.push(("game_versions".into(), json!([game]).to_string())); }
            if let Some(loader) = loader { args.push(("loaders".into(), json!([loader]).to_string())); }
            let raw = match self.get(provider, &format!("/project/{id}/version"), &args, false).await {
                Ok(raw) => raw,
                Err(error) if error.message == "catalog_metadata_budget_exceeded" => {
                    return Ok(json!({
                        "provider":provider.name(), "project_id":id,
                        "pagination":pagination(provider, offset, limit, 0, None),
                        "versions":[], "truncated":true,
                        "warning":"metadata_byte_budget_exceeded; narrow MC/loader filters"
                    }));
                }
                Err(error) => return Err(error),
            };
            let raw = array(&raw)?;
            truncated = raw.len() > VERSION_ITEM_BUDGET;
            let mapped = raw.iter().take(VERSION_ITEM_BUDGET).map(|value| {
                if value["project_id"] != id { return Err(Error::upstream()); }
                version(provider, value)
            }).collect::<Result<Vec<_>>>()?;
            let matching: Vec<_> = mapped.into_iter().filter(|value| matches_version(value, game, loader)).collect();
            accessible_count = matching.len();
            let total = if truncated { None } else { Some(matching.len() as u64) };
            (matching.into_iter().skip(offset).take(limit).collect::<Vec<_>>(), total)
        } else {
            if let Some(game) = game { args.push(("gameVersion".into(), game.into())); }
            if let Some(loader) = loader {
                args.push(("modLoaderType".into(), query::LOADERS.iter().find(|(id, _)| *id == loader).unwrap().1.to_string()));
            }
            args.extend([("index".into(), offset.to_string()), ("pageSize".into(), limit.to_string())]);
            let raw = self.get(provider, &format!("/mods/{id}/files"), &args, false).await?;
            let rows = array(&raw["data"])?;
            if rows.len() > limit { return Err(Error::upstream()); }
            let mapped = rows.iter().map(|value| {
                if string_id(&value["modId"]) != id { return Err(Error::upstream()); }
                version(provider, value)
            }).collect::<Result<Vec<_>>>()?;
            // Never page-local-filter a provider mismatch then reuse its total.
            if mapped.iter().any(|value| !matches_version(value, game, loader)) {
                self.evict(provider, &format!("/mods/{id}/files"), &args);
                return Err(Error {
                    status: StatusCode::BAD_GATEWAY,
                    message: "upstream_version_filter_mismatch", retry: None,
                });
            }
            let total = raw["pagination"]["totalCount"].as_u64();
            truncated = total.is_some_and(|total| total >= 10000);
            (mapped, total)
        };
        let mut paging = pagination(provider, offset, limit, items.len(), total);
        if truncated && provider == Provider::Mr {
            paging["has_more"] = json!(offset + items.len() < accessible_count);
        }
        Ok(json!({
            "provider":provider.name(), "project_id":id,
            "pagination":paging, "versions":items, "truncated":truncated
        }))
    }

    pub async fn version_detail(&self, provider: Provider, id: &str, version_id: &str) -> Result<Value> {
        query::id(provider, version_id)?;
        self.project(provider, id).await?;
        let path = if provider == Provider::Mr {
            format!("/version/{version_id}")
        } else {
            format!("/mods/{id}/files/{version_id}")
        };
        let raw = self.get(provider, &path, &[], false).await?;
        let raw = if provider == Provider::Mr { raw } else { raw["data"].clone() };
        if string_id(&raw["id"]) != version_id
            || string_id(&raw[if provider == Provider::Mr { "project_id" } else { "modId" }]) != id
        {
            self.evict(provider, &path, &[]);
            return Err(Error::missing());
        }
        let mut output = version(provider, &raw)?;
        if provider == Provider::Cf {
            let log = self.get(provider, &format!("/mods/{id}/files/{version_id}/changelog"), &[], false).await?;
            output["changelog"] = log["data"].clone();
        }
        Ok(output)
    }
}

fn dictionary_result(field: &str, result: Result<Vec<Value>>, errors: &mut Vec<Value>) -> Vec<Value> {
    match result {
        Ok(values) => values,
        Err(error) => {
            errors.push(json!({"field":field,"error":error.message}));
            vec![]
        }
    }
}

fn loader_options(provider: Provider) -> Vec<Value> {
    query::LOADERS.iter().filter(|(id, _)| provider == Provider::Cf || *id != "cauldron")
        .map(|(id, _)| json!({
            "id":id, "label":id, "browse_only":!matches!(*id,"fabric"|"forge"|"neoforge")
        })).collect()
}
