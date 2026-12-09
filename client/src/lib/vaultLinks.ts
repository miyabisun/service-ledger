import type { CategoryGroup, Service, VaultLink } from "./api";
import { CATEGORY_LABELS, type Category } from "./services";

export const ESSENTIAL_CATEGORIES: readonly Category[] = [
  "bank",
  "securities",
  "credit_card",
  "payment",
  "insurance",
  "utility",
  "government",
];

export type TriageCategoryFilter = "" | "group:essential" | Category;

export interface TriageCategoryOption {
  value: TriageCategoryFilter;
  label: string;
}

export const TRIAGE_CATEGORY_OPTIONS: readonly TriageCategoryOption[] = [
  { value: "", label: "すべて" },
  { value: "group:essential", label: "金融・生活インフラ" },
  ...(Object.entries(CATEGORY_LABELS) as [Category, string][]).map(
    ([value, label]) => ({ value, label }),
  ),
];

export interface SuggestedLinkEntry {
  key: string;
  service: Service;
  link: VaultLink;
}

/** Expand services into individual suggested link rows for 1-click review. */
export function flattenSuggestedLinks(
  services: readonly Service[],
): SuggestedLinkEntry[] {
  const entries: SuggestedLinkEntry[] = [];
  for (const service of services) {
    for (const link of service.vault_links) {
      if (link.status === "suggested") {
        entries.push({
          key: `${service.id}:${link.cipher_id}`,
          service,
          link,
        });
      }
    }
  }
  return entries;
}

/** Convert a triage category dropdown value into API query parameters. */
export function parseTriageCategoryFilter(value: TriageCategoryFilter): {
  category?: Category;
  categoryGroup?: CategoryGroup;
} {
  if (value === "") {
    return {};
  }
  if (value === "group:essential") {
    return { categoryGroup: "essential" };
  }
  return { category: value };
}

/** Count matching services for a triage category option from API category_counts. */
export function countForTriageCategory(
  counts: Partial<Record<Category, number>> | undefined,
  value: TriageCategoryFilter,
): number {
  if (!counts) {
    return 0;
  }
  if (value === "") {
    return Object.values(counts).reduce((sum, n) => sum + (n ?? 0), 0);
  }
  if (value === "group:essential") {
    return ESSENTIAL_CATEGORIES.reduce(
      (sum, cat) => sum + (counts[cat] ?? 0),
      0,
    );
  }
  return counts[value] ?? 0;
}
