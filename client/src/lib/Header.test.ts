import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import Header from "./Header.svelte";
import { THEME_STORAGE_KEY } from "./theme";

describe("Header menu and theme flow", () => {
  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    window.localStorage.clear();
    delete document.documentElement.dataset.theme;
  });

  it("hamburger opens an anchored dropdown, not a dialog", async () => {
    render(Header);
    const hamburger = screen.getByRole("button", { name: "メニュー" });

    await fireEvent.click(hamburger);

    expect(screen.queryByRole("dialog", { name: "メニュー" })).toBeNull();
    expect(hamburger.getAttribute("aria-expanded")).toBe("true");
    const menu = screen.getByRole("navigation");
    expect(screen.getByRole("banner").contains(menu)).toBe(true);
    const first = menu.querySelector(":scope > :first-child");
    expect(first?.textContent?.trim()).toBe("テーマ設定");
    expect(screen.queryByText("トップ")).toBeNull();
  });

  it("the overlay stays out of the tab order", async () => {
    render(Header);
    await fireEvent.click(screen.getByRole("button", { name: "メニュー" }));

    const overlay = screen.getByRole("button", { name: "メニューを閉じる" });
    expect(overlay.getAttribute("tabindex")).toBe("-1");
  });

  it("Escape and outside click close the dropdown and refocus", async () => {
    render(Header);
    const hamburger = screen.getByRole("button", { name: "メニュー" });

    await fireEvent.click(hamburger);
    await fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("navigation")).toBeNull();
    expect(hamburger.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(hamburger);

    await fireEvent.click(hamburger);
    await fireEvent.click(
      screen.getByRole("button", { name: "メニューを閉じる" }),
    );
    expect(screen.queryByRole("navigation")).toBeNull();
  });

  it("テーマ設定 opens the modal and choices apply without closing", async () => {
    render(Header);
    await fireEvent.click(screen.getByRole("button", { name: "メニュー" }));
    await fireEvent.click(screen.getByRole("button", { name: "テーマ設定" }));

    expect(screen.getByRole("dialog", { name: "テーマ設定" })).toBeTruthy();
    expect(screen.getAllByRole("radio")).toHaveLength(3);

    await fireEvent.click(screen.getByRole("radio", { name: "ライト" }));
    expect(document.documentElement.dataset.theme).toBe("light");
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe("light");
    expect(
      screen
        .getByRole("radio", { name: "ライト" })
        .getAttribute("aria-checked"),
    ).toBe("true");
    expect(screen.getByRole("radiogroup")).toBeTruthy();

    await fireEvent.click(screen.getByRole("radio", { name: "ダーク" }));
    expect(document.documentElement.dataset.theme).toBe("dark");
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe("dark");
    expect(screen.getByRole("radiogroup")).toBeTruthy();

    await fireEvent.click(screen.getByRole("radio", { name: "自動" }));
    expect(document.documentElement.dataset.theme).toBeUndefined();
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBeNull();
    expect(screen.getByRole("radiogroup")).toBeTruthy();
  });

  it("Escape closes the theme modal and focus returns", async () => {
    render(Header);
    const hamburger = screen.getByRole("button", { name: "メニュー" });
    await fireEvent.click(hamburger);
    await fireEvent.click(screen.getByRole("button", { name: "テーマ設定" }));

    await fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("radiogroup")).toBeNull();
    expect(document.activeElement).toBe(hamburger);
  });

  it("Vaultwarden 同期 modal submits master password and clears it after sync", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            configured: true,
            public_url: "https://vault.sis.jp",
            item_count: 0,
            last_synced_at: null,
          }),
          { status: 200 },
        ),
      )
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            items: 5,
            removed: 0,
            confirmed: 3,
            suggested: 1,
            synced_at: "2026-12-08T03:00:00Z",
          }),
          { status: 200 },
        ),
      );
    vi.stubGlobal("fetch", fetchMock);

    render(Header);
    await fireEvent.click(screen.getByRole("button", { name: "メニュー" }));
    await fireEvent.click(
      screen.getByRole("button", { name: "Vaultwarden 同期" }),
    );

    const dialog = screen.getByRole("dialog", { name: "Vaultwarden 同期" });
    expect(dialog).toBeTruthy();
    const input = (await screen.findByLabelText(
      "マスターパスワード",
    )) as HTMLInputElement;
    await fireEvent.input(input, { target: { value: "my-temp-secret" } });
    await fireEvent.click(screen.getByRole("button", { name: "同期する" }));

    await waitFor(() =>
      expect(screen.getByRole("status").textContent).toContain(
        "同期完了: 5 件",
      ),
    );
    expect(input.value).toBe("");
    expect(fetchMock.mock.calls[1][0]).toBe("/api/vaultwarden/sync");
  });

  it("Vaultwarden へ反映 opens the push modal and returns focus on Escape", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            configured: true,
            public_url: "https://vault.sis.jp",
            item_count: 1,
            confirmed_link_count: 1,
            last_synced_at: null,
          }),
          { status: 200 },
        ),
      ),
    );
    render(Header);
    const hamburger = screen.getByRole("button", { name: "メニュー" });
    await fireEvent.click(hamburger);
    await fireEvent.click(
      screen.getByRole("button", { name: "Vaultwarden へ反映" }),
    );

    expect(
      screen.getByRole("dialog", { name: "Vaultwarden へ反映" }),
    ).toBeTruthy();
    await fireEvent.keyDown(window, { key: "Escape" });
    expect(
      screen.queryByRole("dialog", { name: "Vaultwarden へ反映" }),
    ).toBeNull();
    expect(document.activeElement).toBe(hamburger);
  });

  it("Vaultwarden 紐付け整理 opens the links modal and returns focus on Escape", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            configured: true,
            public_url: "https://vault.sis.jp",
            item_count: 0,
            confirmed_link_count: 0,
            suggested_link_count: 0,
            unlinked_service_count: 0,
            unlinked_item_count: 0,
            last_synced_at: null,
          }),
          { status: 200 },
        ),
      ),
    );
    render(Header);
    const hamburger = screen.getByRole("button", { name: "メニュー" });
    await fireEvent.click(hamburger);
    await fireEvent.click(
      screen.getByRole("button", { name: "Vaultwarden 紐付け整理" }),
    );

    expect(
      screen.getByRole("dialog", { name: "Vaultwarden 紐付け整理" }),
    ).toBeTruthy();
    await fireEvent.keyDown(window, { key: "Escape" });
    expect(
      screen.queryByRole("dialog", { name: "Vaultwarden 紐付け整理" }),
    ).toBeNull();
    expect(document.activeElement).toBe(hamburger);
  });
});
