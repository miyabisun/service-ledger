import { describe, expect, it } from "vitest";

import type { Service } from "./api";
import {
  countForTriageCategory,
  flattenSuggestedLinks,
  parseTriageCategoryFilter,
} from "./vaultLinks";

function sampleService(overrides: Partial<Service> = {}): Service {
  return {
    id: 1,
    name: "株式会社サンプル電力",
    website_url: "https://power.example.jp",
    address_change_url: null,
    change_method: "member_page",
    address_status: "old",
    category: "utility",
    source: "fixture",
    note: "",
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-01T00:00:00Z",
    vault_links: [],
    ...overrides,
  };
}

describe("vaultLinks helpers", () => {
  it("flattens only suggested links across services with stable composite keys", () => {
    const services: Service[] = [
      sampleService({
        id: 10,
        vault_links: [
          {
            cipher_id: "c-confirmed",
            name: "Confirmed Entry",
            uris: [],
            status: "confirmed",
            source: "auto",
            url: "https://vault.example/#/vault?itemId=c-confirmed",
          },
          {
            cipher_id: "c-sug-1",
            name: "サンプル電力",
            uris: [],
            status: "suggested",
            source: "auto",
            url: "https://vault.example/#/vault?itemId=c-sug-1",
          },
          {
            cipher_id: "c-sug-2",
            name: "サンプル電力 法人",
            uris: [],
            status: "suggested",
            source: "auto",
            url: "https://vault.example/#/vault?itemId=c-sug-2",
          },
        ],
      }),
      sampleService({
        id: 20,
        name: "テスト銀行",
        vault_links: [],
      }),
    ];

    const flattened = flattenSuggestedLinks(services);
    expect(flattened.map((e) => e.key)).toEqual(["10:c-sug-1", "10:c-sug-2"]);
    expect(flattened[0].service.id).toBe(10);
    expect(flattened[0].link.name).toBe("サンプル電力");
  });

  it("maps triage category filter values to API query fields", () => {
    expect(parseTriageCategoryFilter("")).toEqual({});
    expect(parseTriageCategoryFilter("group:essential")).toEqual({
      categoryGroup: "essential",
    });
    expect(parseTriageCategoryFilter("bank")).toEqual({ category: "bank" });
  });

  it("sums total, essential group, and individual category counts accurately", () => {
    const counts = {
      bank: 3,
      securities: 1,
      credit_card: 2,
      payment: 0,
      insurance: 1,
      utility: 4,
      government: 1,
      shopping: 5,
      dev: 2,
      web: 1,
      other: 3,
    };
    expect(countForTriageCategory(counts, "")).toBe(23);
    expect(countForTriageCategory(counts, "group:essential")).toBe(12);
    expect(countForTriageCategory(counts, "bank")).toBe(3);
    expect(countForTriageCategory(counts, "shopping")).toBe(5);
    expect(countForTriageCategory(undefined, "group:essential")).toBe(0);
  });
});
