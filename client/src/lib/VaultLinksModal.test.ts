import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import VaultLinksModal from "./VaultLinksModal.svelte";
import { onVaultSynced } from "./vaultSync";

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function emptyCategoryCounts(overrides: Record<string, number> = {}) {
  return {
    bank: 0,
    securities: 0,
    credit_card: 0,
    payment: 0,
    insurance: 0,
    utility: 0,
    government: 0,
    shopping: 0,
    dev: 0,
    web: 0,
    other: 0,
    ...overrides,
  };
}

describe("VaultLinksModal", () => {
  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
  });

  it("shows unsynced empty state with button to open Vaultwarden sync", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.example",
          item_count: 0,
          confirmed_link_count: 0,
          suggested_link_count: 0,
          unlinked_service_count: 4,
          unlinked_item_count: 0,
          last_synced_at: null,
        }),
      ),
    );
    const onclose = vi.fn();
    const onopenSync = vi.fn();
    render(VaultLinksModal, { onclose, onopenSync });

    expect(
      await screen.findByText(/Vaultwarden のレコードがまだ同期されていません/),
    ).toBeTruthy();
    await fireEvent.click(
      screen.getByRole("button", { name: "Vaultwarden 同期" }),
    );
    expect(onclose).toHaveBeenCalledTimes(1);
    expect(onopenSync).toHaveBeenCalledTimes(1);
  });

  it("confirms, undoes (unlinks), and rejects suggested links in 1 click", async () => {
    const synced = vi.fn();
    const unsub = onVaultSynced(synced);

    const fetchMock = vi
      .fn<typeof fetch>()
      // Initial status
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.example",
          item_count: 10,
          confirmed_link_count: 1,
          suggested_link_count: 2,
          unlinked_service_count: 2,
          unlinked_item_count: 9,
          last_synced_at: "2026-12-09T00:00:00Z",
        }),
      )
      // Initial suggested list
      .mockResolvedValueOnce(
        jsonResponse({
          services: [
            {
              id: 11,
              name: "株式会社サンプル電力",
              website_url: null,
              address_change_url: null,
              change_method: "member_page",
              address_status: "old",
              category: "utility",
              source: "fixture",
              note: "",
              created_at: "2026-12-01T00:00:00Z",
              updated_at: "2026-12-01T00:00:00Z",
              vault_links: [
                {
                  cipher_id: "cid-power",
                  name: "サンプル電力",
                  uris: ["https://power.example.jp"],
                  status: "suggested",
                  source: "auto",
                  url: "https://vault.example/#/vault?itemId=cid-power",
                },
              ],
            },
            {
              id: 12,
              name: "テストガス株式会社",
              website_url: null,
              address_change_url: null,
              change_method: "unknown",
              address_status: "unknown",
              category: "utility",
              source: "fixture",
              note: "",
              created_at: "2026-12-01T00:00:00Z",
              updated_at: "2026-12-01T00:00:00Z",
              vault_links: [
                {
                  cipher_id: "cid-gas",
                  name: "テストガス",
                  uris: [],
                  status: "suggested",
                  source: "auto",
                  url: "https://vault.example/#/vault?itemId=cid-gas",
                },
              ],
            },
          ],
          counts: { old: 1, changed: 0, unknown: 1 },
          category_counts: emptyCategoryCounts({ utility: 2 }),
        }),
      )
      // PUT confirm cid-power
      .mockResolvedValueOnce(jsonResponse({ id: 11, vault_links: [] }))
      // Refresh status after confirm
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.example",
          item_count: 10,
          confirmed_link_count: 2,
          suggested_link_count: 1,
          unlinked_service_count: 2,
          unlinked_item_count: 8,
          last_synced_at: "2026-12-09T00:00:00Z",
        }),
      )
      // Refresh suggested list after confirm
      .mockResolvedValueOnce(
        jsonResponse({
          services: [
            {
              id: 12,
              name: "テストガス株式会社",
              website_url: null,
              address_change_url: null,
              change_method: "unknown",
              address_status: "unknown",
              category: "utility",
              source: "fixture",
              note: "",
              created_at: "2026-12-01T00:00:00Z",
              updated_at: "2026-12-01T00:00:00Z",
              vault_links: [
                {
                  cipher_id: "cid-gas",
                  name: "テストガス",
                  uris: [],
                  status: "suggested",
                  source: "auto",
                  url: "https://vault.example/#/vault?itemId=cid-gas",
                },
              ],
            },
          ],
          counts: { old: 0, changed: 0, unknown: 1 },
          category_counts: emptyCategoryCounts({ utility: 1 }),
        }),
      )
      // DELETE undo (unlink) cid-power
      .mockResolvedValueOnce(jsonResponse({ id: 11, vault_links: [] }))
      // Refresh status after undo
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.example",
          item_count: 10,
          confirmed_link_count: 1,
          suggested_link_count: 1,
          unlinked_service_count: 3,
          unlinked_item_count: 9,
          last_synced_at: "2026-12-09T00:00:00Z",
        }),
      )
      // Refresh suggested list after undo
      .mockResolvedValueOnce(
        jsonResponse({
          services: [
            {
              id: 12,
              name: "テストガス株式会社",
              website_url: null,
              address_change_url: null,
              change_method: "unknown",
              address_status: "unknown",
              category: "utility",
              source: "fixture",
              note: "",
              created_at: "2026-12-01T00:00:00Z",
              updated_at: "2026-12-01T00:00:00Z",
              vault_links: [
                {
                  cipher_id: "cid-gas",
                  name: "テストガス",
                  uris: [],
                  status: "suggested",
                  source: "auto",
                  url: "https://vault.example/#/vault?itemId=cid-gas",
                },
              ],
            },
          ],
          counts: { old: 0, changed: 0, unknown: 1 },
          category_counts: emptyCategoryCounts({ utility: 1 }),
        }),
      )
      // DELETE reject cid-gas
      .mockResolvedValueOnce(jsonResponse({ id: 12, vault_links: [] }))
      // Refresh status after reject
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.example",
          item_count: 10,
          confirmed_link_count: 1,
          suggested_link_count: 0,
          unlinked_service_count: 4,
          unlinked_item_count: 9,
          last_synced_at: "2026-12-09T00:00:00Z",
        }),
      )
      // Refresh suggested list -> empty!
      .mockResolvedValueOnce(
        jsonResponse({
          services: [],
          counts: { old: 0, changed: 0, unknown: 0 },
          category_counts: emptyCategoryCounts(),
        }),
      );
    vi.stubGlobal("fetch", fetchMock);

    render(VaultLinksModal, { onclose: vi.fn(), onopenPush: vi.fn() });

    expect(await screen.findByText("株式会社サンプル電力")).toBeTruthy();

    // Confirm first suggestion
    const confirmButtons = screen.getAllByRole("button", { name: "確定" });
    await fireEvent.click(confirmButtons[0]);

    await waitFor(() =>
      expect(fetchMock).toHaveBeenCalledWith(
        "/api/services/11/vault-links/cid-power",
        expect.objectContaining({ method: "PUT" }),
      ),
    );
    expect(synced).toHaveBeenCalledTimes(1);
    expect(
      await screen.findByText(
        /「株式会社サンプル電力」と「サンプル電力」の紐付けを確定しました/,
      ),
    ).toBeTruthy();

    // Undo (unlink) directly from feedback banner
    await fireEvent.click(screen.getByRole("button", { name: "解除" }));
    await waitFor(() =>
      expect(fetchMock).toHaveBeenCalledWith(
        "/api/services/11/vault-links/cid-power",
        expect.objectContaining({ method: "DELETE" }),
      ),
    );
    expect(
      await screen.findByText(
        /「株式会社サンプル電力」と「サンプル電力」の紐付けを解除しました/,
      ),
    ).toBeTruthy();
    expect(synced).toHaveBeenCalledTimes(2);

    // Reject remaining suggestion -> empty state appears
    await fireEvent.click(screen.getByRole("button", { name: "却下" }));
    await waitFor(() =>
      expect(fetchMock).toHaveBeenCalledWith(
        "/api/services/12/vault-links/cid-gas",
        expect.objectContaining({ method: "DELETE" }),
      ),
    );
    expect(
      await screen.findByText("推論候補のリンクはありません。"),
    ).toBeTruthy();

    unsub();
  });

  it("filters unlinked services by essential group, links manually, and unlinks via pair action", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      // Initial status
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.example",
          item_count: 5,
          confirmed_link_count: 1,
          suggested_link_count: 0,
          unlinked_service_count: 2,
          unlinked_item_count: 4,
          last_synced_at: "2026-12-09T00:00:00Z",
        }),
      )
      // Initial suggested list (empty)
      .mockResolvedValueOnce(
        jsonResponse({
          services: [],
          counts: { old: 0, changed: 0, unknown: 0 },
          category_counts: emptyCategoryCounts(),
        }),
      )
      // Unlinked services tab load
      .mockResolvedValueOnce(
        jsonResponse({
          services: [
            {
              id: 21,
              name: "未リンク銀行",
              website_url: "https://bank.example.jp",
              address_change_url: null,
              change_method: "member_page",
              address_status: "old",
              category: "bank",
              source: "fixture",
              note: "",
              created_at: "2026-12-01T00:00:00Z",
              updated_at: "2026-12-01T00:00:00Z",
              vault_links: [],
            },
            {
              id: 22,
              name: "未リンクショップ",
              website_url: "https://shop.example.jp",
              address_change_url: null,
              change_method: "member_page",
              address_status: "unknown",
              category: "shopping",
              source: "fixture",
              note: "",
              created_at: "2026-12-01T00:00:00Z",
              updated_at: "2026-12-01T00:00:00Z",
              vault_links: [],
            },
          ],
          counts: { old: 1, changed: 0, unknown: 1 },
          category_counts: emptyCategoryCounts({ bank: 1, shopping: 1 }),
        }),
      )
      // Filter by essential group
      .mockResolvedValueOnce(
        jsonResponse({
          services: [
            {
              id: 21,
              name: "未リンク銀行",
              website_url: "https://bank.example.jp",
              address_change_url: null,
              change_method: "member_page",
              address_status: "old",
              category: "bank",
              source: "fixture",
              note: "",
              created_at: "2026-12-01T00:00:00Z",
              updated_at: "2026-12-01T00:00:00Z",
              vault_links: [],
            },
          ],
          counts: { old: 1, changed: 0, unknown: 0 },
          category_counts: emptyCategoryCounts({ bank: 1, shopping: 1 }),
        }),
      )
      // Open inline picker -> fetch vault items
      .mockResolvedValueOnce(
        jsonResponse({
          items: [
            {
              cipher_id: "cid-bank-portal",
              name: "Bank Online Portal",
              uris: ["https://direct.bank.example.jp"],
              url: "https://vault.example/#/vault?itemId=cid-bank-portal",
              is_non_service: false,
            },
          ],
          total_count: 1,
          non_service_count: 0,
          excluded_non_service_count: 0,
        }),
      )
      // PUT link
      .mockResolvedValueOnce(jsonResponse({ id: 21, vault_links: [] }))
      // Refresh status after link
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.example",
          item_count: 5,
          confirmed_link_count: 2,
          suggested_link_count: 0,
          unlinked_service_count: 1,
          unlinked_item_count: 3,
          last_synced_at: "2026-12-09T00:00:00Z",
        }),
      )
      // DELETE unlink
      .mockResolvedValueOnce(jsonResponse({ id: 21, vault_links: [] }))
      // Refresh status after unlink
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.example",
          item_count: 5,
          confirmed_link_count: 1,
          suggested_link_count: 0,
          unlinked_service_count: 2,
          unlinked_item_count: 4,
          last_synced_at: "2026-12-09T00:00:00Z",
        }),
      );
    vi.stubGlobal("fetch", fetchMock);

    render(VaultLinksModal, { onclose: vi.fn() });
    await screen.findByText("推論候補のリンクはありません。");

    // Keyboard navigation with ArrowRight switches to 未リンクサービス tab
    const suggestedTab = screen.getByRole("tab", { name: /候補リンク/ });
    await fireEvent.keyDown(suggestedTab, { key: "ArrowRight" });

    expect(await screen.findByText("未リンク銀行")).toBeTruthy();

    // Select 金融・生活インフラ
    const catSelect = screen.getByLabelText("カテゴリ") as HTMLSelectElement;
    await fireEvent.change(catSelect, { target: { value: "group:essential" } });
    await waitFor(() =>
      expect(fetchMock).toHaveBeenCalledWith(
        "/api/services?category_group=essential&vault_link=unlinked",
        expect.any(Object),
      ),
    );

    // Expand picker and link
    await fireEvent.click(
      screen.getByRole("button", { name: "紐付け先を選ぶ" }),
    );
    expect(await screen.findByText("Bank Online Portal")).toBeTruthy();
    await fireEvent.click(screen.getByRole("button", { name: "紐付ける" }));

    await waitFor(() =>
      expect(fetchMock).toHaveBeenCalledWith(
        "/api/services/21/vault-links/cid-bank-portal",
        expect.objectContaining({ method: "PUT" }),
      ),
    );
    expect(await screen.findByText("紐付け済み")).toBeTruthy();

    // Unlink via pair button
    await fireEvent.click(screen.getByRole("button", { name: "解除" }));
    await waitFor(() =>
      expect(fetchMock).toHaveBeenCalledWith(
        "/api/services/21/vault-links/cid-bank-portal",
        expect.objectContaining({ method: "DELETE" }),
      ),
    );
    expect(
      await screen.findByRole("button", { name: "紐付け先を選ぶ" }),
    ).toBeTruthy();
  });

  it("excludes non-service vault items by default and supports toggling and linking", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      // Initial status
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.example",
          item_count: 5,
          confirmed_link_count: 1,
          suggested_link_count: 0,
          unlinked_service_count: 1,
          unlinked_item_count: 4,
          last_synced_at: "2026-12-09T00:00:00Z",
        }),
      )
      // Initial suggested
      .mockResolvedValueOnce(
        jsonResponse({
          services: [],
          counts: { old: 0, changed: 0, unknown: 0 },
          category_counts: emptyCategoryCounts(),
        }),
      )
      // Unlinked Vault items (exclude_non_services=true)
      .mockResolvedValueOnce(
        jsonResponse({
          items: [
            {
              cipher_id: "cid-web-1",
              name: "Example Cloud",
              uris: ["https://cloud.example.com"],
              url: "https://vault.example/#/vault?itemId=cid-web-1",
              is_non_service: false,
            },
          ],
          total_count: 3,
          non_service_count: 2,
          excluded_non_service_count: 2,
        }),
      )
      // Uncheck exclude_non_services -> includes local IP / dev token
      .mockResolvedValueOnce(
        jsonResponse({
          items: [
            {
              cipher_id: "cid-web-1",
              name: "Example Cloud",
              uris: ["https://cloud.example.com"],
              url: "https://vault.example/#/vault?itemId=cid-web-1",
              is_non_service: false,
            },
            {
              cipher_id: "cid-ip-1",
              name: "Home Router",
              uris: ["http://192.168.1.1"],
              url: "https://vault.example/#/vault?itemId=cid-ip-1",
              is_non_service: true,
            },
          ],
          total_count: 3,
          non_service_count: 2,
          excluded_non_service_count: 0,
        }),
      );
    vi.stubGlobal("fetch", fetchMock);

    render(VaultLinksModal, { onclose: vi.fn() });
    await screen.findByText("推論候補のリンクはありません。");

    await fireEvent.click(screen.getByRole("tab", { name: /未リンク Vault/ }));
    expect(await screen.findByText("Example Cloud")).toBeTruthy();
    expect(screen.getByText(/除外 2 件/)).toBeTruthy();
    expect(fetchMock).toHaveBeenCalledWith(
      "/api/vaultwarden/items?unlinked_only=true&exclude_non_services=true",
      expect.any(Object),
    );

    const toggle = screen.getByRole("checkbox", {
      name: /非サービス項目を除外/,
    }) as HTMLInputElement;
    expect(toggle.checked).toBe(true);

    await fireEvent.click(toggle);
    expect(await screen.findByText("Home Router")).toBeTruthy();
    expect(screen.getByText("非サービス")).toBeTruthy();
    expect(fetchMock).toHaveBeenCalledWith(
      "/api/vaultwarden/items?unlinked_only=true",
      expect.any(Object),
    );
  });
});
