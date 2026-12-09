import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { Service } from "../lib/api";
import { rememberListSearch } from "../lib/listReturn";
import { initRouter } from "../lib/router.svelte";
import Edit from "./Edit.svelte";

const SERVICE: Service = {
  id: 5,
  name: "Example Mobile",
  website_url: "https://www.example.com/",
  address_change_url: null,
  change_method: "unknown",
  address_status: "old",
  category: "other",
  source: "fictional mail",
  note: "memo",
  created_at: "2026-09-26T00:00:00Z",
  updated_at: "2026-09-26T01:00:00Z",
  vault_links: [],
};

function json(payload: unknown, status = 200): Response {
  return new Response(JSON.stringify(payload), { status });
}

describe("Edit", () => {
  let teardown: (() => void) | undefined;

  afterEach(() => {
    cleanup();
    teardown?.();
    vi.unstubAllGlobals();
    rememberListSearch("");
    window.history.replaceState(null, "", "/");
  });

  async function open(fetchMock: ReturnType<typeof vi.fn<typeof fetch>>) {
    vi.stubGlobal("fetch", fetchMock);
    window.history.replaceState(null, "", "/services/5");
    teardown = initRouter();
    render(Edit, { props: { id: "5" } });
    await waitFor(() =>
      expect(
        screen.getByRole("heading", { name: "Example Mobile" }),
      ).toBeTruthy(),
    );
  }

  it("saves the whole form as a PATCH and returns to the filtered list", async () => {
    rememberListSearch("?status=old&category=securities");
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(json(SERVICE))
      .mockResolvedValueOnce(
        json({ ...SERVICE, address_status: "changed", category: "securities" }),
      );
    await open(fetchMock);

    await fireEvent.click(screen.getByRole("radio", { name: "変更済み" }));
    await fireEvent.change(screen.getByLabelText("カテゴリ"), {
      target: { value: "securities" },
    });
    await fireEvent.input(screen.getByLabelText("住所変更ページ URL"), {
      target: { value: "https://www.example.com/address" },
    });
    await fireEvent.input(screen.getByLabelText("Web サイト URL"), {
      target: { value: "" },
    });
    expect(
      screen
        .getByRole("link", { name: "住所変更ページを開く (新しいタブ)" })
        .getAttribute("href"),
    ).toBe("https://www.example.com/address");
    await fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() => expect(window.location.pathname).toBe("/"));
    expect(window.location.search).toBe("?status=old&category=securities");
    const [url, init] = fetchMock.mock.calls[1];
    expect(url).toBe("/api/services/5");
    expect(init?.method).toBe("PATCH");
    expect(JSON.parse(String(init?.body))).toEqual({
      name: "Example Mobile",
      website_url: null,
      address_change_url: "https://www.example.com/address",
      change_method: "unknown",
      address_status: "changed",
      category: "securities",
      source: "fictional mail",
      note: "memo",
    });
  });

  it("keeps the input and links to the existing record on a duplicate", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(json(SERVICE))
      .mockResolvedValueOnce(
        json(
          {
            error: "同じ名前または同じ Web サイトのサービスが登録済みです",
            code: "duplicate",
            existing_id: 9,
          },
          409,
        ),
      );
    await open(fetchMock);
    await fireEvent.input(screen.getByLabelText("名前"), {
      target: { value: "Example Power" },
    });
    await fireEvent.click(screen.getByRole("button", { name: "保存" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("登録済みです");
    expect(document.activeElement).toBe(alert);
    expect(
      screen
        .getByRole("link", { name: "登録済みのサービスを開く" })
        .getAttribute("href"),
    ).toBe("/services/9");
    expect((screen.getByLabelText("名前") as HTMLInputElement).value).toBe(
      "Example Power",
    );
    expect(window.location.pathname).toBe("/services/5");
  });

  it("deletes only after confirmation", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(json(SERVICE))
      .mockResolvedValueOnce(new Response(null, { status: 204 }));
    await open(fetchMock);

    await fireEvent.click(screen.getByRole("button", { name: "削除" }));
    const dialog = screen.getByRole("dialog", { name: "サービスの削除" });
    expect(dialog.textContent).toContain("「Example Mobile」");
    expect(fetchMock).toHaveBeenCalledTimes(1);
    await fireEvent.click(screen.getByRole("button", { name: "キャンセル" }));
    expect(screen.queryByRole("dialog")).toBeNull();

    await fireEvent.click(screen.getByRole("button", { name: "削除" }));
    await fireEvent.click(screen.getByRole("button", { name: "削除する" }));
    await waitFor(() => expect(window.location.pathname).toBe("/"));
    expect(fetchMock.mock.calls[1][1]?.method).toBe("DELETE");
  });

  it("explains a missing service with a way back", async () => {
    vi.stubGlobal(
      "fetch",
      vi
        .fn<typeof fetch>()
        .mockResolvedValue(json({ error: "x", code: "not_found" }, 404)),
    );
    render(Edit, { props: { id: "404" } });
    expect(await screen.findByText("サービスが見つかりません")).toBeTruthy();
    expect(
      screen.getByRole("link", { name: "一覧へ戻る" }).getAttribute("href"),
    ).toBe("/");
  });

  it("confirms suggested links, unlinks, and trashes Vaultwarden items on linked delete", async () => {
    const withSuggested: Service = {
      ...SERVICE,
      vault_links: [
        {
          cipher_id: "cid-1",
          name: "Example Mobile Vault",
          uris: ["https://www.example.com"],
          status: "suggested",
          source: "auto",
          url: "https://vault.sis.jp/#/vault?itemId=cid-1",
        },
      ],
    };
    const withConfirmed: Service = {
      ...SERVICE,
      vault_links: [
        {
          ...withSuggested.vault_links[0],
          status: "confirmed",
          source: "manual",
        },
      ],
    };
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(json(withSuggested))
      .mockResolvedValueOnce(json(withConfirmed))
      .mockResolvedValueOnce(new Response(null, { status: 204 }));
    await open(fetchMock);

    expect(screen.getByText("推論候補あり")).toBeTruthy();
    await fireEvent.click(screen.getByRole("button", { name: "確定" }));
    await waitFor(() => expect(screen.getByText("紐付け済み")).toBeTruthy());
    expect(fetchMock.mock.calls[1][0]).toBe(
      "/api/services/5/vault-links/cid-1",
    );
    expect(fetchMock.mock.calls[1][1]?.method).toBe("PUT");

    await fireEvent.click(screen.getByRole("button", { name: "削除" }));
    const dialog = screen.getByRole("dialog", { name: "サービスの削除" });
    expect(dialog.textContent).toContain("Example Mobile Vault");
    const checkbox = screen.getByRole("checkbox", {
      name: /Vaultwarden のレコードもゴミ箱へ移動する/,
    }) as HTMLInputElement;
    expect(checkbox.checked).toBe(false);
    await fireEvent.click(checkbox);
    expect(checkbox.checked).toBe(true);

    await fireEvent.click(screen.getByRole("button", { name: "削除する" }));
    await waitFor(() => expect(window.location.pathname).toBe("/"));
    expect(fetchMock.mock.calls[2][0]).toBe(
      "/api/services/5?trash_vault_items=true",
    );
    expect(fetchMock.mock.calls[2][1]?.method).toBe("DELETE");
  });
});
