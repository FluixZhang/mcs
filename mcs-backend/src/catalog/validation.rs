//! Validate the metadata contract before admitting a response to the success cache.
use super::*;

pub(super) fn response(provider: Provider, path: &str, value: &Value) -> Result<()> {
    let parts: Vec<_> = path.trim_matches('/').split('/').collect();
    let valid = match (provider, parts.as_slice()) {
        (Provider::Mr, ["search"]) => valid_rows(&value["hits"], |hit| {
            stable_id(provider, &hit["project_id"])
                && hit.get("project_type").is_none_or(|kind| kind == "mod")
        }),
        (Provider::Cf, ["mods", "search"]) => valid_rows(&value["data"], |hit| {
            stable_id(provider, &hit["id"]) && hit["gameId"] == 432 && hit["classId"] == 6
        }),
        (Provider::Mr, ["tag", "category"]) => valid_rows(value, |row| {
            row["name"].is_string() && row["project_type"].is_string()
        }),
        (Provider::Mr, ["tag", "game_version"]) => valid_rows(value, |row| row["version"].is_string()),
        (Provider::Mr, ["tag", "license"]) => valid_rows(value, |row| {
            row["short"].is_string() && row["name"].is_string()
        }),
        (Provider::Cf, ["categories"]) => valid_rows(&value["data"], |row| {
            stable_id(provider, &row["id"])
        }),
        (Provider::Cf, ["minecraft", "version"]) => valid_rows(&value["data"], |row| {
            row["versionString"].is_string()
        }),
        (Provider::Mr, ["project", id]) => {
            value["id"] == *id && value["project_type"] == "mod"
        }
        (Provider::Cf, ["mods", id]) => {
            same_id(&value["data"]["id"], id)
                && value["data"]["gameId"] == 432 && value["data"]["classId"] == 6
        }
        (Provider::Mr, ["project", id, "version"]) => valid_rows(value, |row| {
            row["project_id"] == *id && version_shape(provider, row)
        }),
        (Provider::Cf, ["mods", id, "files"]) => valid_rows(&value["data"], |row| {
            same_id(&row["modId"], id) && version_shape(provider, row)
        }),
        (Provider::Mr, ["version_file", hash]) => {
            hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && stable_id(provider, &value["project_id"]) && version_shape(provider, value)
                && value["files"].as_array().is_some_and(|files| files.iter().any(|file|
                    file.pointer("/hashes/sha1").and_then(Value::as_str).is_some_and(|h| h.eq_ignore_ascii_case(hash))))
        }
        (Provider::Mr, ["version", id]) => {
            value["id"] == *id && stable_id(provider, &value["project_id"])
                && version_shape(provider, value)
        }
        (Provider::Cf, ["mods", id, "files", version_id]) => {
            same_id(&value["data"]["id"], version_id)
                && same_id(&value["data"]["modId"], id)
                && version_shape(provider, &value["data"])
        }
        (Provider::Cf, ["mods", _, "description"])
        | (Provider::Cf, ["mods", _, "files", _, "changelog"]) => value["data"].is_string(),
        (Provider::Mr, ["team", _, "members"]) => valid_rows(value, |row| {
            row["user"]["id"].is_string() && row["user"]["username"].is_string()
        }),
        _ => false,
    };
    if valid { Ok(()) } else { Err(Error::upstream()) }
}

fn valid_rows(value: &Value, valid: impl Fn(&Value) -> bool) -> bool {
    value.as_array().is_some_and(|rows| rows.iter().all(valid))
}

fn stable_id(provider: Provider, value: &Value) -> bool {
    let id = super::mapping::string_id(value);
    id.as_str().is_some_and(|id| query::id(provider, id).is_ok())
}

fn same_id(value: &Value, expected: &str) -> bool {
    super::mapping::string_id(value).as_str() == Some(expected)
}

fn version_shape(provider: Provider, value: &Value) -> bool {
    stable_id(provider, &value["id"])
        && if provider == Provider::Mr {
            valid_rows(&value["game_versions"], Value::is_string)
                && valid_rows(&value["loaders"], Value::is_string)
        } else {
            valid_rows(&value["gameVersions"], Value::is_string)
        }
}
