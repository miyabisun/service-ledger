import { describe, expect, it } from "vitest";

import type { VaultPushPreviewResponse } from "./api";
import { computeEffectivePushPlan } from "./vaultPush";

const samplePreview: VaultPushPreviewResponse = {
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
  missing_in_vault: 1,
};

describe("computeEffectivePushPlan", () => {
  it("computes counts and folders when both name and folder are enabled", () => {
    const plan = computeEffectivePushPlan(samplePreview, {
      updateName: true,
      updateFolder: true,
      skipOtherFolder: true,
      preserveExistingFolder: true,
      excludedIds: new Set(),
    });
    expect(plan.toUpdateCount).toBe(2);
    expect(plan.unchangedCount).toBe(1);
    expect(plan.excludedCount).toBe(0);
    expect(plan.missingInVault).toBe(1);
    expect(plan.foldersToCreate).toEqual(["クレジットカード"]);
    expect(plan.foldersReused).toEqual(["銀行"]);
  });

  it("drops new folder creation when the only item needing it is excluded", () => {
    const plan = computeEffectivePushPlan(samplePreview, {
      updateName: true,
      updateFolder: true,
      skipOtherFolder: true,
      preserveExistingFolder: true,
      excludedIds: new Set(["c-card"]),
    });
    expect(plan.toUpdateCount).toBe(1);
    expect(plan.excludedCount).toBe(1);
    expect(plan.foldersToCreate).toEqual([]);
    expect(plan.foldersReused).toEqual(["銀行"]);
  });

  it("recalculates diffs when switching to name-only mode", () => {
    const plan = computeEffectivePushPlan(samplePreview, {
      updateName: true,
      updateFolder: false,
      skipOtherFolder: true,
      preserveExistingFolder: true,
      excludedIds: new Set(),
    });
    expect(plan.toUpdateCount).toBe(2);
    expect(plan.foldersToCreate).toEqual([]);
    expect(plan.foldersReused).toEqual([]);
    expect(
      plan.changedItems.every((x) => x.nameChanged && !x.folderChanged),
    ).toBe(true);
  });

  it("skips other category folder and preserves existing folders according to protection flags", () => {
    const protectedPreview: VaultPushPreviewResponse = {
      items: [
        {
          service_id: 10,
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
          service_id: 11,
          service_name: "独自フォルダ銀行",
          category: "bank",
          cipher_id: "c-custom",
          current_name: "old-custom-bank",
          target_name: "独自フォルダ銀行",
          name_changed: true,
          current_folder: "個人フォルダ",
          target_folder: "個人フォルダ",
          target_folder_exists: false,
          folder_changed: false,
          status: "update",
        },
      ],
      folders_to_create: [],
      folders_existing: [],
      to_update: 1,
      unchanged: 1,
      excluded: 0,
      missing_in_vault: 0,
    };

    const withProtection = computeEffectivePushPlan(protectedPreview, {
      updateName: true,
      updateFolder: true,
      skipOtherFolder: true,
      preserveExistingFolder: true,
      excludedIds: new Set(),
    });
    expect(withProtection.toUpdateCount).toBe(1);
    expect(withProtection.unchangedCount).toBe(1);
    expect(withProtection.foldersToCreate).toEqual([]);
    expect(withProtection.changedItems[0].folderChanged).toBe(false);
    expect(withProtection.changedItems[0].targetFolder).toBe("個人フォルダ");

    const withoutProtection = computeEffectivePushPlan(protectedPreview, {
      updateName: true,
      updateFolder: true,
      skipOtherFolder: false,
      preserveExistingFolder: false,
      excludedIds: new Set(),
    });
    expect(withoutProtection.toUpdateCount).toBe(2);
    expect(withoutProtection.unchangedCount).toBe(0);
    expect(withoutProtection.foldersToCreate).toEqual(["その他", "銀行"]);
    expect(
      withoutProtection.changedItems.every((entry) => entry.folderChanged),
    ).toBe(true);
  });
});
