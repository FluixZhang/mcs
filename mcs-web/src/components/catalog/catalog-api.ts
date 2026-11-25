// Catalog-only DTOs. No installer or instance write models cross this boundary.
export type CatalogProvider = 'curseforge' | 'modrinth';
export type CatalogProjectRef = { provider: CatalogProvider; project_id: string };
export type CatalogPage = { offset: number; limit: number; returned: number; total: number | null; has_more: boolean; max_reachable: number | null };
export type CatalogHit = {
  project_id: string; slug: string | null; name: string | null; summary: string | null;
  authors: { name: string; id: string | null }[] | null; icon_url: string | null;
  categories: { id: string; name: string }[]; downloads: number | null; updated_at: string | null;
  project_environments: string[] | null; compatibility: string;
};
// A direct project lookup has no search hit; CatalogDetail fetches the full record by ID.
export const directCatalogHit = (project_id: string, name: string): CatalogHit => ({
  project_id, name, slug: null, summary: null, authors: null, icon_url: null, categories: [],
  downloads: null, updated_at: null, project_environments: null, compatibility: 'unknown',
});
export type CatalogSearch = { provider: CatalogProvider; applied_filters: Record<string, string>; pagination: CatalogPage; hits: CatalogHit[] };
export type CatalogVersion = {
  version_id: string; name: string | null; version_number: string | null; game_versions: string[]; loaders: string[];
  release_type: string | null; published_at: string | null;
  dependencies: { project_id: string | null; version_id: string | null; relation: string; project_name?: string | null; summary?: string | null; icon_url?: string | null; version_name?: string | null; file_name?: string | null; resolution?: string }[] | null;
  dependencies_truncated?: boolean; changelog: string | null; changelog_format: string; environment: unknown;
};

export type CatalogOption = { id: string; label?: string; name?: string; parent_id?: string | null; browse_only?: boolean };
export type CatalogCapabilities = {
  provider: CatalogProvider; available: boolean; unavailable_reason: string | null; supported_fields: string[]; sorts: CatalogOption[]; loaders: CatalogOption[];
  limits: { limit: number; offset_window: number | null; category_count: number; game_version_count: number; loader_count: number };
  loader_requires_game_version: boolean; category_modes: ('any' | 'all')[]; multi_value_semantics: string; group_fields: string[]; warnings: string[];
};
export type CatalogDictionaries = { provider: CatalogProvider; categories: CatalogOption[]; game_versions: CatalogOption[]; loaders: CatalogOption[]; environments: CatalogOption[]; licenses: CatalogOption[]; disclosures: CatalogOption[]; disclosures_input: string; dictionary_errors: { field: string; error: string }[]; game_versions_source: string };
export type CatalogProject = CatalogHit & { provider: CatalogProvider; description: string | null; description_format: string; website_url: string | null };
export type CatalogVersions = { provider: CatalogProvider; project_id: string; pagination: CatalogPage; versions: CatalogVersion[]; truncated: boolean; warning?: string };

export const catalogRoot = '/api/catalog/mods';
export const catalogProjectPath = (provider: CatalogProvider, project: string) => `${catalogRoot}/${provider}/${encodeURIComponent(project)}`;
export const catalogDate = (value: string | null) => {
  if (!value) return '未提供';
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleDateString('zh-CN');
};
const environmentLabels: Record<string, string> = { client_and_server: '客户端与服务端', client_only: '仅客户端', client_only_server_optional: '客户端必需 / 服务端可选', singleplayer_only: '仅单人游戏', server_only: '仅服务端', server_only_client_optional: '服务端必需 / 客户端可选', dedicated_server_only: '仅专用服务端', client_or_server: '客户端或服务端', client_or_server_prefers_both: '任一端（推荐双端）', unknown: '未知' };
export const catalogEnvironment = (value: string) => environmentLabels[value] || value;
