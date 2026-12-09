import type { AddressStatus, Category, ChangeMethod } from "./services";

export type VaultLinkStatus = "confirmed" | "suggested";
export type VaultLinkSource = "auto" | "manual";

export interface VaultLink {
  cipher_id: string;
  name: string;
  uris: string[];
  status: VaultLinkStatus;
  source: VaultLinkSource;
  url: string;
}

export interface VaultItemSummary {
  cipher_id: string;
  name: string;
  uris: string[];
  url: string;
  is_non_service?: boolean;
}

export interface VaultItemsResponse {
  items: VaultItemSummary[];
  total_count?: number;
  non_service_count?: number;
  excluded_non_service_count?: number;
}

export interface VaultStatus {
  configured: boolean;
  public_url: string;
  item_count: number;
  confirmed_link_count: number;
  suggested_link_count?: number;
  unlinked_service_count?: number;
  unlinked_item_count?: number;
  last_synced_at: string | null;
}

export type VaultLinkFilter = "confirmed" | "suggested" | "unlinked";
export type CategoryGroup = "essential";

export interface VaultSyncResult {
  items: number;
  removed: number;
  confirmed: number;
  suggested: number;
  synced_at: string;
}

export type VaultPushItemStatus = "update" | "unchanged" | "excluded";

export interface VaultPushPreviewItem {
  service_id: number;
  service_name: string;
  category: Category;
  cipher_id: string;
  current_name: string;
  target_name: string;
  name_changed: boolean;
  current_folder: string | null;
  target_folder: string | null;
  target_folder_exists: boolean;
  folder_changed: boolean;
  status: VaultPushItemStatus;
}

export interface VaultPushPreviewResponse {
  items: VaultPushPreviewItem[];
  folders_to_create: string[];
  folders_existing: string[];
  to_update: number;
  unchanged: number;
  excluded: number;
  missing_in_vault: number;
}

export interface VaultPushFailure {
  service_id: number;
  service_name: string;
  cipher_id: string;
  error: string;
}

export interface VaultPushApplyResponse {
  updated: number;
  skipped: number;
  excluded: number;
  missing_in_vault: number;
  failed: number;
  folders_created: string[];
  folders_reused: string[];
  failures: VaultPushFailure[];
}

export interface VaultPushRequest {
  master_password: string;
  update_name: boolean;
  update_folder: boolean;
  skip_other_folder?: boolean;
  preserve_existing_folder?: boolean;
  exclude_cipher_ids: string[];
}

export interface Service {
  id: number;
  name: string;
  website_url: string | null;
  address_change_url: string | null;
  change_method: ChangeMethod;
  address_status: AddressStatus;
  category: Category;
  source: string;
  note: string;
  created_at: string;
  updated_at: string;
  vault_links: VaultLink[];
}

export type ServiceFields = Omit<
  Service,
  "id" | "created_at" | "updated_at" | "vault_links"
>;

export interface ServiceList {
  services: Service[];
  counts: Record<AddressStatus, number>;
  category_counts: Record<Category, number>;
}

/** A response the server rejected, with its `{error, code, existing_id}` body. */
export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
    readonly existingId?: number,
  ) {
    super(message);
  }
}

async function request<T>(url: string, init: RequestInit = {}): Promise<T> {
  const response = await fetch(url, init);
  if (!response.ok) {
    let body: { error?: string; code?: string; existing_id?: number } = {};
    try {
      body = await response.json();
    } catch {
      // Non-JSON errors keep the status only.
    }
    throw new ApiError(
      response.status,
      body.code ?? "http",
      body.error ?? `HTTP ${response.status}`,
      body.existing_id,
    );
  }
  return (response.status === 204 ? undefined : await response.json()) as T;
}

export function fetchServices(
  params: {
    q: string;
    status: string;
    category?: string;
    categoryGroup?: CategoryGroup | "";
    vaultLink?: VaultLinkFilter | "";
  },
  signal?: AbortSignal,
): Promise<ServiceList> {
  const search = new URLSearchParams();
  if (params.q.trim()) {
    search.set("q", params.q.trim());
  }
  if (params.status) {
    search.set("address_status", params.status);
  }
  if (params.category) {
    search.set("category", params.category);
  }
  if (params.categoryGroup) {
    search.set("category_group", params.categoryGroup);
  }
  if (params.vaultLink) {
    search.set("vault_link", params.vaultLink);
  }
  const query = search.toString();
  return request(`/api/services${query ? `?${query}` : ""}`, { signal });
}

export function fetchService(
  id: string,
  signal?: AbortSignal,
): Promise<Service> {
  return request(`/api/services/${encodeURIComponent(id)}`, { signal });
}

export function updateService(
  id: number,
  fields: ServiceFields,
): Promise<Service> {
  return request(`/api/services/${id}`, {
    method: "PATCH",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(fields),
  });
}

export function deleteService(
  id: number,
  options?: { trashVaultItems?: boolean },
): Promise<void> {
  const query = options?.trashVaultItems ? "?trash_vault_items=true" : "";
  return request(`/api/services/${id}${query}`, { method: "DELETE" });
}

export function fetchVaultStatus(signal?: AbortSignal): Promise<VaultStatus> {
  return request("/api/vaultwarden/status", { signal });
}

export function syncVaultwarden(
  masterPassword: string,
): Promise<VaultSyncResult> {
  return request("/api/vaultwarden/sync", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ master_password: masterPassword }),
  });
}

export function previewVaultPush(
  payload: VaultPushRequest,
): Promise<VaultPushPreviewResponse> {
  return request("/api/vaultwarden/push/preview", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(payload),
  });
}

export function applyVaultPush(
  payload: VaultPushRequest,
): Promise<VaultPushApplyResponse> {
  return request("/api/vaultwarden/push", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(payload),
  });
}

export interface FetchVaultItemsOptions {
  q?: string;
  unlinkedOnly?: boolean;
  excludeNonServices?: boolean;
}

export function fetchVaultItems(
  queryOrOptions?: string | FetchVaultItemsOptions,
  signal?: AbortSignal,
): Promise<VaultItemsResponse> {
  const opts: FetchVaultItemsOptions =
    typeof queryOrOptions === "string"
      ? { q: queryOrOptions }
      : (queryOrOptions ?? {});
  const search = new URLSearchParams();
  if (opts.q && opts.q.trim()) {
    search.set("q", opts.q.trim());
  }
  if (opts.unlinkedOnly) {
    search.set("unlinked_only", "true");
  }
  if (opts.excludeNonServices) {
    search.set("exclude_non_services", "true");
  }
  const query = search.toString();
  return request(`/api/vaultwarden/items${query ? `?${query}` : ""}`, {
    signal,
  });
}

export function confirmVaultLink(
  serviceId: number,
  cipherId: string,
): Promise<Service> {
  return request(
    `/api/services/${serviceId}/vault-links/${encodeURIComponent(cipherId)}`,
    { method: "PUT" },
  );
}

export function unlinkVaultLink(
  serviceId: number,
  cipherId: string,
): Promise<Service> {
  return request(
    `/api/services/${serviceId}/vault-links/${encodeURIComponent(cipherId)}`,
    { method: "DELETE" },
  );
}
