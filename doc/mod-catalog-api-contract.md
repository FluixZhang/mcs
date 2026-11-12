# Mod catalog API contract (implementation handoff)

All endpoints GET only, authenticated `auth_session` cookie. No download/install actions. Provider exactly `modrinth|curseforge`. Errors JSON `{error:string,retry_after:number|null}` with 400 invalid/unsupported filter, 401 auth, 404 unknown identity, 429 rate limit (Retry-After header), 502 upstream failure, 503 CF missing key/busy.

## Routes

- `/api/catalog/mods/capabilities?provider=modrinth`
- `/api/catalog/mods/filters?provider=modrinth`
- `/api/catalog/mods/search?provider=modrinth&q=...`
- `/api/catalog/mods/:provider/:project_id`
- `/api/catalog/mods/:provider/:project_id/versions?game_version=1.20.1&loader=fabric&offset=0&limit=16`
- `/api/catalog/mods/:provider/:project_id/versions/:version_id`
- `/api/catalog/assets/:opaque_key` authenticated image bytes (icon_url is this local URL or null).

Dependency detail enrichment is read-only: at most 32 distinct `(project_id, version_id)` pairs, concurrency 4, a shared 5-second wall-clock budget, and no recursive resolution. MR version-only edges resolve their owning project; a project/version mismatch never borrows another project's name. Names, summaries and local opaque icons come from verified provider metadata, not IDs or guesses. Failed metadata remains null; file-only edges retain the declared filename. UI presents name/icon cards, not project/version IDs. Retrieving a version again can retry failed or budget-limited metadata.

IDs are stable IDs, not slugs. CF numeric IDs serialized as strings. All JSON snake_case.

## Search query

Common: `provider` required; `q`, `game_version`, `loader`, `category`, `sort`, `offset` (default 0), `limit` (default 16, max 50).

Multi-select: `categories`, `game_versions`, `loaders` are JSON string arrays encoded as a query value, e.g. `categories=["407","412"]`; singular and plural for one dimension cannot coexist. `category_mode=any|all`: CF only all (default), MR any (default) or all. CF categories AND, MC versions OR, loaders OR; dimensions AND. Limits categories 10, CF versions 4/loaders 5, MR versions 16/loaders 5 (no Cauldron in Modrinth official loader dictionary). CF loader needs MC version.

MR: `environment`, `open_source=true|false`, `license`, `author`, `disclosures` (JSON string array), `groups` (typed JSON array of arrays). Inner OR, outer AND; extra groups AND with common controls. Term `{field,value}` where field is category, loader, game_version, environment, open_source, license, author, disclosure, project_id. Never raw facets. Loader/category cannot mix in one OR group.

CF: `author_id`, `primary_author_id`, `slug`, `game_version_type_id`, `sort_order=asc|desc` (requires non-default sort).

Sort IDs common default/downloads/updated; MR relevance/newest/follows; CF featured/popularity/name/author/category/game_version/early_access/featured_released/released/rating. Name default asc; other CF non-default desc.

## Responses

```ts
type Provider = 'modrinth' | 'curseforge';
type Pagination = {offset:number;limit:number;returned:number;total:number|null;has_more:boolean;max_reachable:number|null};
type Hit = {
 project_id:string;slug:string|null;name:string|null;summary:string|null;
 authors:Array<{name:string;id:string|null}>|null;
 icon_url:string|null;
 categories:Array<{id:string;name:string}>;
 downloads:number|null;updated_at:string|null;
 project_environments:string[]|null;
 compatibility:'not_checked';
};
type SearchResponse = {provider:Provider;applied_filters:Record<string,string>;pagination:Pagination;hits:Hit[]};
type Detail = Hit & {provider:Provider;description:string|null;description_format:'markdown'|'html';website_url:string|null};
type Version = {
 version_id:string;name:string|null;version_number:string|null;
 game_versions:string[];loaders:string[];
 release_type:'release'|'beta'|'alpha'|null;published_at:string|null;
 dependencies:Array<{
   project_id:string|null;version_id:string|null;relation:string;file_name?:string|null;
   // Resolved only on single-version detail, never the version list.
   project_name?:string|null;summary?:string|null;icon_url?:string|null;version_name?:string|null;
   resolution?:'resolved'|'unavailable'|'budget'|'version_mismatch'|'file_only';
 }>|null;
 dependencies_truncated?:boolean; // Detail enrichment count/time budget reached; declared rows remain.
 changelog:string|null;changelog_format:'markdown'|'html';environment:unknown|null;
};
type VersionsResponse = {provider:Provider;project_id:string;pagination:Pagination;versions:Version[];truncated:boolean;warning?:string};
// Single version endpoint returns Version directly.
type FiltersResponse = {
 provider:Provider;
 categories:Array<{id:string;name:string;parent_id:string|null}>;
 game_versions:Array<{id:string;name:string}>;
 loaders:Array<{id:string;label:string;browse_only:boolean}>;
 environments:Array<{id:string;label:string}>;
 licenses:Array<{id:string;name:string}>;
 disclosures:Array<{id:string;label:string}>;
 disclosures_input:string; // official enum allowlist, disclosures provides translated labels
 dictionary_errors:Array<{field:string;error:string}>;
 game_versions_source:Provider;
};
type CapabilitiesResponse = {
 provider:Provider;available:boolean;unavailable_reason:string|null;
 supported_fields:string[];
 sorts:Array<{id:string;label:string}>;
 loaders:Array<{id:string;label:string;browse_only:boolean}>;
 limits:{limit:number;offset_window:number|null;category_count:number;game_version_count:number;loader_count:number};
 loader_requires_game_version:boolean;category_modes:Array<'any'|'all'>;
 multi_value_semantics:string;group_fields:string[];warnings:string[];
};
```

CF search total is platform-returned count, potentially capped at 10000, not an assertion of uncapped global count. No per-card full detail/version fetch. Search tags are project aggregates: compatibility always not_checked. Versions verifies same-row MC+loader intersection; budget exhaustion returns truncated and never asserts exhaustive absence. MR max_reachable null means unknown, not infinity. Details/changelogs untrusted markup: use existing frontend sanitization. No file URLs/hashes/download action fields in Version.
