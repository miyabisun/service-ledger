import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import VaultPushModal from "./VaultPushModal.svelte";
import { onVaultSynced } from "./vaultSync";

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

describe("VaultPushModal", () => {
  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
  });

  it("shows unconfigured notice when Vaultwarden API is not configured", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValueOnce(
        jsonResponse({
          configured: false,
          public_url: "https://vault.sis.jp",
          item_count: 0,
          confirmed_link_count: 0,
          last_synced_at: null,
        }),
      ),
    );
    render(VaultPushModal, { onclose: vi.fn() });

    expect(
      await screen.findByText(
        /サーバーに Vaultwarden API が設定されていません/,
      ),
    ).toBeTruthy();
    expect(screen.queryByLabelText("マスターパスワード")).toBeNull();
  });

  it("shows empty notice when there are zero confirmed links", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.sis.jp",
          item_count: 10,
          confirmed_link_count: 0,
          last_synced_at: "2026-12-09T00:00:00Z",
        }),
      ),
    );
    render(VaultPushModal, { onclose: vi.fn() });

    expect(
      await screen.findByText(
        /確定リンク済みの Vaultwarden アイテムがありません/,
      ),
    ).toBeTruthy();
    expect(screen.queryByLabelText("マスターパスワード")).toBeNull();
  });

  it("shows auth error and clears password on 401 preview response", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.sis.jp",
          item_count: 2,
          confirmed_link_count: 2,
          last_synced_at: "2026-12-09T00:00:00Z",
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse(
          {
            error:
              "マスターパスワードが正しくないか、Vault の復号に失敗しました",
            code: "vaultwarden_auth",
          },
          401,
        ),
      );
    vi.stubGlobal("fetch", fetchMock);
    render(VaultPushModal, { onclose: vi.fn() });

    const input = (await screen.findByLabelText(
      "マスターパスワード",
    )) as HTMLInputElement;
    await fireEvent.input(input, { target: { value: "bad-password" } });
    await fireEvent.click(
      screen.getByRole("button", { name: "プレビューを取得" }),
    );

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("マスターパスワードが正しくない");
    expect(input.value).toBe("");
  });

  it("previews diffs, allows individual exclusion, applies, and notifies sync", async () => {
    const syncedListener = vi.fn();
    const unsub = onVaultSynced(syncedListener);
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.sis.jp",
          item_count: 3,
          confirmed_link_count: 3,
          last_synced_at: "2026-12-09T00:00:00Z",
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          items: [
            {
              service_id: 1,
              service_name: "サンプル銀行",
              category: "bank",
              cipher_id: "c-bank",
              current_name: "example-bank.jp",
              target_name: "サンプル銀行",
              name_changed: true,
              current_folder: null,
              target_folder: "銀行",
              target_folder_exists: true,
              folder_changed: true,
              status: "update",
            },
            {
              service_id: 2,
              service_name: "サンプルカード",
              category: "credit_card",
              cipher_id: "c-card",
              current_name: "Old Card",
              target_name: "サンプルカード",
              name_changed: true,
              current_folder: null,
              target_folder: "クレジットカード",
              target_folder_exists: false,
              folder_changed: true,
              status: "update",
            },
            {
              service_id: 3,
              service_name: "整理済み銀行",
              category: "bank",
              cipher_id: "c-same",
              current_name: "整理済み銀行",
              target_name: "整理済み銀行",
              name_changed: false,
              current_folder: "銀行",
              target_folder: "銀行",
              target_folder_exists: true,
              folder_changed: false,
              status: "unchanged",
            },
          ],
          folders_to_create: ["クレジットカード"],
          folders_existing: ["銀行"],
          to_update: 2,
          unchanged: 1,
          excluded: 0,
          missing_in_vault: 0,
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          updated: 1,
          skipped: 1,
          excluded: 1,
          missing_in_vault: 0,
          failed: 0,
          folders_created: [],
          folders_reused: ["銀行"],
          failures: [],
        }),
      );
    vi.stubGlobal("fetch", fetchMock);

    render(VaultPushModal, { onclose: vi.fn() });
    const input = await screen.findByLabelText("マスターパスワード");
    await fireEvent.input(input, { target: { value: "good-password" } });
    await fireEvent.click(
      screen.getByRole("button", { name: "プレビューを取得" }),
    );

    expect(
      await screen.findByRole("button", { name: "2 件を反映する" }),
    ).toBeTruthy();
    expect(screen.getByText(/これはプレビューです（未反映）/)).toBeTruthy();
    expect(screen.getByText("新規作成フォルダ")).toBeTruthy();
    expect(screen.getByText("変更なしのアイテム（1 件）")).toBeTruthy();

    // Uncheck the card item -> count drops to 1 and new folder banner disappears.
    const cardCheckbox = screen.getByRole("checkbox", {
      name: /サンプルカード/,
    });
    await fireEvent.click(cardCheckbox);
    expect(screen.getByRole("button", { name: "1 件を反映する" })).toBeTruthy();
    expect(screen.queryByText("新規作成フォルダ")).toBeNull();

    // Apply
    await fireEvent.click(
      screen.getByRole("button", { name: "1 件を反映する" }),
    );
    await waitFor(() => {
      const text = screen.getByRole("status").textContent ?? "";
      expect(text).toContain("反映完了:");
      expect(text).toContain("更新 1 件");
      expect(text).toContain("スキップ 1 件");
      expect(text).toContain("除外 1 件");
    });
    expect(syncedListener).toHaveBeenCalledTimes(1);

    const applyBody = JSON.parse(String(fetchMock.mock.calls[2][1]?.body));
    expect(applyBody).toEqual({
      master_password: "good-password",
      update_name: true,
      update_folder: true,
      skip_other_folder: true,
      preserve_existing_folder: true,
      exclude_cipher_ids: ["c-card"],
    });
    unsub();
  });

  it("displays partial failures clearly and offers re-preview", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.sis.jp",
          item_count: 2,
          confirmed_link_count: 2,
          last_synced_at: null,
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          items: [
            {
              service_id: 1,
              service_name: "失敗銀行",
              category: "bank",
              cipher_id: "c-fail",
              current_name: "fail.example",
              target_name: "失敗銀行",
              name_changed: true,
              current_folder: null,
              target_folder: "銀行",
              target_folder_exists: false,
              folder_changed: true,
              status: "update",
            },
          ],
          folders_to_create: ["銀行"],
          folders_existing: [],
          to_update: 1,
          unchanged: 0,
          excluded: 0,
          missing_in_vault: 0,
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          updated: 0,
          skipped: 0,
          excluded: 0,
          missing_in_vault: 0,
          failed: 1,
          folders_created: [],
          folders_reused: [],
          failures: [
            {
              service_id: 1,
              service_name: "失敗銀行",
              cipher_id: "c-fail",
              error: "アイテムの更新に失敗しました (HTTP 500)",
            },
          ],
        }),
      );
    vi.stubGlobal("fetch", fetchMock);

    render(VaultPushModal, { onclose: vi.fn() });
    await fireEvent.input(await screen.findByLabelText("マスターパスワード"), {
      target: { value: "good-password" },
    });
    await fireEvent.click(
      screen.getByRole("button", { name: "プレビューを取得" }),
    );
    await fireEvent.click(
      await screen.findByRole("button", { name: "1 件を反映する" }),
    );

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("失敗銀行");
    expect(alert.textContent).toContain("HTTP 500");
    expect(screen.getByRole("button", { name: "再プレビュー" })).toBeTruthy();
  });

  it("shows up-to-date state when preview has zero changes", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.sis.jp",
          item_count: 1,
          confirmed_link_count: 1,
          last_synced_at: null,
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          items: [
            {
              service_id: 1,
              service_name: "整理済み銀行",
              category: "bank",
              cipher_id: "c-same",
              current_name: "整理済み銀行",
              target_name: "整理済み銀行",
              name_changed: false,
              current_folder: "銀行",
              target_folder: "銀行",
              target_folder_exists: true,
              folder_changed: false,
              status: "unchanged",
            },
          ],
          folders_to_create: [],
          folders_existing: [],
          to_update: 0,
          unchanged: 1,
          excluded: 0,
          missing_in_vault: 0,
        }),
      );
    vi.stubGlobal("fetch", fetchMock);

    render(VaultPushModal, { onclose: vi.fn() });
    await fireEvent.input(await screen.findByLabelText("マスターパスワード"), {
      target: { value: "good-password" },
    });
    await fireEvent.click(
      screen.getByRole("button", { name: "プレビューを取得" }),
    );

    expect(
      await screen.findByText(/更新が必要なアイテムはありません/),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: /件を反映する/ })).toBeNull();
  });

  it("toggles folder protection options in preview and forwards them on apply", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(
        jsonResponse({
          configured: true,
          public_url: "https://vault.sis.jp",
          item_count: 2,
          confirmed_link_count: 2,
          last_synced_at: null,
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          items: [
            {
              service_id: 1,
              service_name: "未分類メモ",
              category: "other",
              cipher_id: "c-other",
              current_name: "未分類メモ",
              target_name: "未分類メモ",
              name_changed: false,
              current_folder: null,
              target_folder: null,
              target_folder_exists: false,
              folder_changed: false,
              status: "unchanged",
            },
            {
              service_id: 2,
              service_name: "独自フォルダ銀行",
              category: "bank",
              cipher_id: "c-custom",
              current_name: "独自フォルダ銀行",
              target_name: "独自フォルダ銀行",
              name_changed: false,
              current_folder: "個人フォルダ",
              target_folder: "個人フォルダ",
              target_folder_exists: false,
              folder_changed: false,
              status: "unchanged",
            },
          ],
          folders_to_create: [],
          folders_existing: [],
          to_update: 0,
          unchanged: 2,
          excluded: 0,
          missing_in_vault: 0,
        }),
      )
      .mockResolvedValueOnce(
        jsonResponse({
          updated: 2,
          skipped: 0,
          excluded: 0,
          missing_in_vault: 0,
          failed: 0,
          folders_created: ["その他", "銀行"],
          folders_reused: [],
          failures: [],
        }),
      );
    vi.stubGlobal("fetch", fetchMock);

    render(VaultPushModal, { onclose: vi.fn() });
    const passwordInput = await screen.findByLabelText("マスターパスワード");
    const skipOtherForm = screen.getByRole("checkbox", {
      name: "「その他」はフォルダ対象外",
    }) as HTMLInputElement;
    const preserveForm = screen.getByRole("checkbox", {
      name: "既存フォルダは上書きしない",
    }) as HTMLInputElement;
    expect(skipOtherForm.checked).toBe(true);
    expect(preserveForm.checked).toBe(true);

    // Unchecking folder reflection hides folder protection options.
    const folderToggle = screen.getByRole("checkbox", {
      name: "カテゴリ別フォルダを反映",
    });
    await fireEvent.click(folderToggle);
    expect(
      screen.queryByRole("checkbox", {
        name: "「その他」はフォルダ対象外",
      }),
    ).toBeNull();
    await fireEvent.click(folderToggle);

    await fireEvent.input(passwordInput, {
      target: { value: "good-password" },
    });
    await fireEvent.click(
      screen.getByRole("button", { name: "プレビューを取得" }),
    );

    expect(
      await screen.findByText(/更新が必要なアイテムはありません/),
    ).toBeTruthy();

    // Uncheck both protection options in preview -> both items become pending updates.
    await fireEvent.click(
      screen.getByRole("checkbox", {
        name: "「その他」はフォルダ対象外",
      }),
    );
    expect(screen.getByRole("button", { name: "1 件を反映する" })).toBeTruthy();
    await fireEvent.click(
      screen.getByRole("checkbox", { name: "既存フォルダは上書きしない" }),
    );
    expect(screen.getByRole("button", { name: "2 件を反映する" })).toBeTruthy();
    expect(screen.getByText("新規作成フォルダ")).toBeTruthy();

    await fireEvent.click(
      screen.getByRole("button", { name: "2 件を反映する" }),
    );
    await waitFor(() => {
      expect(screen.getByRole("status").textContent).toContain("更新 2 件");
    });

    const previewBody = JSON.parse(String(fetchMock.mock.calls[1][1]?.body));
    expect(previewBody.skip_other_folder).toBe(true);
    expect(previewBody.preserve_existing_folder).toBe(true);

    const applyBody = JSON.parse(String(fetchMock.mock.calls[2][1]?.body));
    expect(applyBody).toEqual({
      master_password: "good-password",
      update_name: true,
      update_folder: true,
      skip_other_folder: false,
      preserve_existing_folder: false,
      exclude_cipher_ids: [],
    });
  });
});
