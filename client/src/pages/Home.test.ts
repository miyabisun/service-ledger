import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { Service } from "../lib/api";
import { listHref } from "../lib/listReturn";
import Home from "./Home.svelte";

function service(overrides: Partial<Service>): Service {
  return {
    id: 1,
    name: "Example Mobile",
    website_url: "https://www.example.com/",
    address_change_url: "https://www.example.com/account/address",
    change_method: "member_page",
    address_status: "old",
    category: "utility",
    source: "fixture",
    note: "",
    created_at: "2026-09-26T00:00:00Z",
    updated_at: "2026-09-26T00:00:00Z",
    vault_links: [],
    ...overrides,
  };
}

const SERVICES = [
  service({}),
  service({
    id: 2,
    name: "Example Power",
    website_url: null,
    address_change_url: "javascript:alert(1)",
    change_method: "phone_or_paper",
    address_status: "changed",
    category: "bank",
  }),
];

function listResponse(services: Service[]): Response {
  const counts = { old: 0, changed: 0, unknown: 0 };
  const category_counts = {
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
  };
  for (const s of services) {
    counts[s.address_status] += 1;
    category_counts[s.category] += 1;
  }
  return new Response(JSON.stringify({ services, counts, category_counts }), {
    status: 200,
  });
}

function listContainer(): HTMLElement {
  const container = document.querySelector<HTMLElement>("[data-state]");
  if (!container) throw new Error("list container was not found");
  return container;
}

describe("Home", () => {
  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.useRealTimers();
    window.history.replaceState(null, "", "/");
  });

  it("renders cards with status, method, host and a safe address-change link", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn<typeof fetch>().mockResolvedValue(listResponse(SERVICES)),
    );
    render(Home);
    expect(listContainer().dataset.state).toBe("loading");
    expect(screen.getByText("読み込み中…")).toBeTruthy();
    await waitFor(() => expect(listContainer().dataset.state).toBe("success"));

    const edit = screen.getByRole("link", { name: /Example Mobile\s*旧住所/ });
    expect(edit.getAttribute("href")).toBe("/services/1");
    expect(edit.textContent).toContain("光熱・通信");
    expect(edit.textContent).toContain("会員ページ · example.com");
    const change = screen.getByRole("link", {
      name: "Example Mobile の住所変更ページ (新しいタブ)",
    });
    expect(change.getAttribute("href")).toBe(
      "https://www.example.com/account/address",
    );
    expect(change.getAttribute("target")).toBe("_blank");
    expect(change.getAttribute("rel")).toBe("noopener noreferrer");
    // A stored non-web URL never becomes a link.
    expect(
      screen.queryByRole("link", { name: /Example Power の住所変更/ }),
    ).toBeNull();
    expect(
      screen.getByRole("button", { name: /すべて/ }).textContent,
    ).toContain("2");
    expect(
      screen.getByRole("button", { name: /旧住所/ }).textContent,
    ).toContain("1");
    const categorySelect = screen.getByLabelText(
      "カテゴリ",
    ) as HTMLSelectElement;
    expect(categorySelect.options[0].textContent).toContain("すべて (2)");
    expect(
      [...categorySelect.options].find((o) => o.value === "bank")?.textContent,
    ).toContain("銀行 (1)");
  });

  it("sends search, status and category to the server and mirrors them in the URL", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockImplementation(() => Promise.resolve(listResponse(SERVICES)));
    vi.stubGlobal("fetch", fetchMock);
    window.history.replaceState(
      null,
      "",
      "/?q=mobile&status=old&category=utility",
    );
    render(Home);
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
    expect(String(fetchMock.mock.calls[0][0])).toBe(
      "/api/services?q=mobile&address_status=old&category=utility",
    );
    const input = screen.getByRole("searchbox", {
      name: "名前・URL・メモで検索",
    }) as HTMLInputElement;
    expect(input.value).toBe("mobile");
    const categorySelect = screen.getByLabelText(
      "カテゴリ",
    ) as HTMLSelectElement;
    expect(categorySelect.value).toBe("utility");
    expect(categorySelect.dataset.active).toBe("true");
    expect(
      screen
        .getByRole("button", { name: /旧住所/ })
        .getAttribute("aria-pressed"),
    ).toBe("true");

    await fireEvent.click(screen.getByRole("button", { name: /すべて/ }));
    await fireEvent.change(categorySelect, { target: { value: "bank" } });
    await fireEvent.input(input, { target: { value: "power" } });
    await waitFor(() =>
      expect(String(fetchMock.mock.lastCall?.[0])).toBe(
        "/api/services?q=power&category=bank",
      ),
    );
    expect(window.location.search).toBe("?q=power&category=bank");
    expect(listHref()).toBe("/?q=power&category=bank");
  });

  it("ignores an invalid category in the URL and falls back to all", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockImplementation(() => Promise.resolve(listResponse(SERVICES)));
    vi.stubGlobal("fetch", fetchMock);
    window.history.replaceState(null, "", "/?category=crypto");
    render(Home);
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
    expect(String(fetchMock.mock.calls[0][0])).toBe("/api/services");
    const categorySelect = screen.getByLabelText(
      "カテゴリ",
    ) as HTMLSelectElement;
    expect(categorySelect.value).toBe("");
    expect(window.location.search).toBe("");
  });

  it("search and status filter stay in the URL across reloads", async () => {
    const found = [40, 41, 42, 43, 44, 45, 46, 47, 48, 49].map((n) =>
      service({
        id: n,
        name: `Example Service 0${n}`,
        address_status: n % 3 === 0 ? "old" : "unknown",
      }),
    );
    const old = found.filter((s) => s.address_status === "old");
    const answers: Record<string, Service[]> = {
      "/api/services": SERVICES,
      "/api/services?q=service04": found,
      "/api/services?q=service04&address_status=old": old,
      "/api/services?q=no+such+service&address_status=old": [],
    };
    vi.stubGlobal(
      "fetch",
      vi.fn<typeof fetch>().mockImplementation((input) => {
        const services = answers[String(input)];
        if (!services) throw new Error(`unexpected request ${String(input)}`);
        return Promise.resolve(listResponse(services));
      }),
    );
    const names = () =>
      [...document.querySelectorAll(".card .name")].map((n) => n.textContent);
    render(Home);
    await waitFor(() => expect(listContainer().dataset.state).toBe("success"));
    await fireEvent.input(screen.getByRole("searchbox"), {
      target: { value: "service04" },
    });
    await waitFor(() => expect(names()).toHaveLength(10));
    await fireEvent.click(screen.getByRole("button", { name: /^旧住所/ }));
    await waitFor(() =>
      expect(names()).toEqual([
        "Example Service 042",
        "Example Service 045",
        "Example Service 048",
      ]),
    );
    expect(window.location.search).toBe("?q=service04&status=old");
    expect(
      document.querySelectorAll('.card .badge[data-status="old"]'),
    ).toHaveLength(3);

    // A reload renders the page again from the URL it left.
    cleanup();
    render(Home);
    const search = screen.getByRole("searchbox", {
      name: "名前・URL・メモで検索",
    }) as HTMLInputElement;
    expect(search.value).toBe("service04");
    expect(
      screen
        .getByRole("button", { name: /^旧住所/ })
        .getAttribute("aria-pressed"),
    ).toBe("true");
    await waitFor(() => expect(names()).toHaveLength(3));
    await fireEvent.input(search, { target: { value: "no such service" } });
    await waitFor(() =>
      expect(screen.getByRole("status").textContent).toBe(
        "一致するサービスがありません",
      ),
    );
  });

  it("distinguishes an empty ledger from no matches", async () => {
    vi.stubGlobal(
      "fetch",
      vi
        .fn<typeof fetch>()
        .mockImplementation(() => Promise.resolve(listResponse([]))),
    );
    render(Home);
    await waitFor(() => expect(listContainer().dataset.state).toBe("empty"));
    expect(screen.getByText("サービスはまだ登録されていません")).toBeTruthy();

    await fireEvent.input(screen.getByRole("searchbox"), {
      target: { value: "missing" },
    });
    await waitFor(() =>
      expect(screen.getByRole("status").textContent).toBe(
        "一致するサービスがありません",
      ),
    );

    await fireEvent.input(screen.getByRole("searchbox"), {
      target: { value: "" },
    });
    await fireEvent.change(screen.getByLabelText("カテゴリ"), {
      target: { value: "bank" },
    });
    await waitFor(() =>
      expect(screen.getByRole("status").textContent).toBe(
        "一致するサービスがありません",
      ),
    );
  });

  it("shows the error state and recovers through the retry button", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce(listResponse(SERVICES));
    vi.stubGlobal("fetch", fetchMock);
    render(Home);
    await waitFor(() => expect(listContainer().dataset.state).toBe("error"));
    expect(screen.getByText("読み込みに失敗しました")).toBeTruthy();
    await fireEvent.click(screen.getByRole("button", { name: "再試行" }));
    await waitFor(() => expect(listContainer().dataset.state).toBe("success"));
  });

  it("reloads when the tab becomes visible again", async () => {
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockImplementation(() => Promise.resolve(listResponse(SERVICES)));
    vi.stubGlobal("fetch", fetchMock);
    render(Home);
    await waitFor(() => expect(listContainer().dataset.state).toBe("success"));
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      value: "visible",
    });
    document.dispatchEvent(new Event("visibilitychange"));
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(2));
  });

  it("shows Vaultwarden link status, record name, and direct external link", async () => {
    const linked = [
      service({
        id: 1,
        name: "Example Mobile",
        vault_links: [
          {
            cipher_id: "cid-1",
            name: "Example Mobile Main",
            uris: ["https://www.example.com"],
            status: "confirmed",
            source: "auto",
            url: "https://vault.sis.jp/#/vault?itemId=cid-1",
          },
          {
            cipher_id: "cid-2",
            name: "Example Mobile Sub",
            uris: ["https://www.example.com"],
            status: "confirmed",
            source: "auto",
            url: "https://vault.sis.jp/#/vault?itemId=cid-2",
          },
        ],
      }),
      service({
        id: 2,
        name: "株式会社サンプル電力",
        vault_links: [
          {
            cipher_id: "cid-3",
            name: "サンプル電力",
            uris: [],
            status: "suggested",
            source: "auto",
            url: "https://vault.sis.jp/#/vault?itemId=cid-3",
          },
        ],
      }),
      service({
        id: 3,
        name: "Example Water",
        vault_links: [],
      }),
    ];
    vi.stubGlobal(
      "fetch",
      vi.fn<typeof fetch>().mockResolvedValue(listResponse(linked)),
    );
    render(Home);
    await waitFor(() => expect(listContainer().dataset.state).toBe("success"));

    expect(screen.getByText("紐付け済み")).toBeTruthy();
    expect(screen.getByText("他 1 件")).toBeTruthy();
    const vwLink = screen.getByRole("link", {
      name: "Example Mobile の Vaultwarden レコード (Example Mobile Main) を開く (新しいタブ)",
    });
    expect(vwLink.getAttribute("href")).toBe(
      "https://vault.sis.jp/#/vault?itemId=cid-1",
    );
    expect(vwLink.getAttribute("target")).toBe("_blank");
    expect(vwLink.getAttribute("rel")).toBe("noopener noreferrer");

    expect(screen.getByText("推論候補あり")).toBeTruthy();
    expect(screen.getByText(/未紐付け/)).toBeTruthy();
  });
});
