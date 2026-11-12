//! Explicit public projections: never serialize upstream file objects wholesale.
use super::*;

pub(super) fn array(value: &Value) -> Result<&Vec<Value>> {
    value.as_array().ok_or_else(Error::upstream)
}

pub(super) fn string_id(value: &Value) -> Value {
    if value.is_string() {
        value.clone()
    } else if let Some(number) = value.as_u64() {
        json!(number.to_string())
    } else {
        Value::Null
    }
}

pub(super) fn pagination(provider: Provider, offset: usize, limit: usize, returned: usize, total: Option<u64>) -> Value {
    json!({
        "offset":offset, "limit":limit, "returned":returned, "total":total,
        "has_more":total.map(|total| (offset + returned) < total as usize).unwrap_or(returned == limit)
            && (provider != Provider::Cf || offset + limit < 10000),
        "max_reachable":if provider == Provider::Cf { Some(10000) } else { None }
    })
}

impl Catalog {
    pub(super) fn hit(&self, provider: Provider, value: &Value) -> Result<Value> {
        let mr = provider == Provider::Mr;
        let project_id = if mr {
            value.get("project_id").unwrap_or(&value["id"])
        } else {
            &value["id"]
        };
        let project_id = string_id(project_id);
        query::id(provider, project_id.as_str().ok_or_else(Error::upstream)?)
            .map_err(|_| Error::upstream())?;
        let categories: Vec<_> = value["categories"].as_array().into_iter().flatten().map(|category| {
            if mr {
                json!({"id":category,"name":category})
            } else {
                json!({"id":string_id(&category["id"]),"name":category["name"]})
            }
        }).collect();
        let authors = if mr {
            value["author"].as_str().map(|name| json!([{"name":name,"id":null}])).unwrap_or(Value::Null)
        } else {
            value["authors"].as_array().map(|authors| json!(authors.iter().map(|author| {
                json!({"name":author["name"],"id":string_id(&author["id"])})
            }).collect::<Vec<_>>())).unwrap_or(Value::Null)
        };
        let icon = self.icon(provider, if mr {
            value["icon_url"].as_str()
        } else {
            value.pointer("/logo/thumbnailUrl").and_then(Value::as_str)
        });
        Ok(json!({
            "project_id":project_id, "slug":value["slug"],
            "name":value[if mr {"title"} else {"name"}],
            "summary":value[if mr {"description"} else {"summary"}],
            "authors":authors, "icon_url":icon, "categories":categories,
            "downloads":value[if mr {"downloads"} else {"downloadCount"}],
            "updated_at":if mr {value.get("date_modified").unwrap_or(&value["updated"])} else {&value["dateModified"]},
            "project_environments":if mr {
                value.get("environment").filter(|value| value.is_array()).cloned().unwrap_or(Value::Null)
            } else {Value::Null},
            "compatibility":"not_checked"
        }))
    }
}

pub(super) fn version(provider: Provider, value: &Value) -> Result<Value> {
    let mr = provider == Provider::Mr;
    let version_id = string_id(&value["id"]);
    query::id(provider, version_id.as_str().ok_or_else(Error::upstream)?)
        .map_err(|_| Error::upstream())?;
    let (games, loaders) = if mr {
        (value["game_versions"].clone(), value["loaders"].clone())
    } else {
        let raw = array(&value["gameVersions"])?;
        let loaders: Vec<_> = raw.iter().filter_map(Value::as_str).map(str::to_ascii_lowercase)
            .filter(|label| query::LOADERS.iter().any(|(id, _)| id == label)).collect();
        // Exact labels, never substring-match Forge inside NeoForge.
        let games: Vec<_> = raw.iter().filter_map(Value::as_str)
            .filter(|label| label.as_bytes().first().is_some_and(u8::is_ascii_digit)).collect();
        (json!(games), json!(loaders))
    };
    let dependencies = value["dependencies"].as_array().map(|dependencies| {
        dependencies.iter().map(|dependency| {
            if mr {
                json!({
                    "project_id":dependency["project_id"], "version_id":dependency["version_id"],
                    "relation":dependency["dependency_type"],
                    "file_name":dependency["file_name"].as_str()
                })
            } else {
                json!({
                    "project_id":string_id(&dependency["modId"]), "version_id":null,
                    "relation":match dependency["relationType"].as_u64() {
                        Some(1) => "embedded", Some(2) => "optional", Some(3) => "required",
                        Some(4) => "tool", Some(5) => "incompatible", Some(6) => "include", _ => "unknown"
                    }
                })
            }
        }).collect::<Vec<_>>()
    });
    Ok(json!({
        "version_id":version_id, "name":value[if mr {"name"} else {"displayName"}],
        "version_number":if mr {value["version_number"].clone()} else {Value::Null},
        "game_versions":games, "loaders":loaders,
        "release_type":if mr {value["version_type"].clone()} else {
            match value["releaseType"].as_u64() {
                Some(1) => json!("release"), Some(2) => json!("beta"), Some(3) => json!("alpha"), _ => Value::Null
            }
        },
        "published_at":value[if mr {"date_published"} else {"fileDate"}],
        "dependencies":dependencies,
        "changelog":if mr {value["changelog"].clone()} else {Value::Null},
        "changelog_format":if mr {"markdown"} else {"html"},
        "environment":value.get("environment").cloned().unwrap_or(Value::Null)
    }))
}

pub(super) fn matches_version(value: &Value, game: Option<&str>, loader: Option<&str>) -> bool {
    [("game_versions", game), ("loaders", loader)].iter().all(|(key, wanted)| {
        wanted.is_none_or(|wanted| value[*key].as_array()
            .is_some_and(|labels| labels.iter().any(|label| label.as_str() == Some(wanted))))
    })
}
