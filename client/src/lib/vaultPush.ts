import type { VaultPushPreviewItem, VaultPushPreviewResponse } from "./api";
import { CATEGORY_LABELS } from "./services";

export interface EffectivePushItem {
  item: VaultPushPreviewItem;
  nameChanged: boolean;
  folderChanged: boolean;
  targetName: string;
  targetFolder: string | null;
  hasChange: boolean;
  excluded: boolean;
  willUpdate: boolean;
}

export interface EffectivePushPlan {
  changedItems: EffectivePushItem[];
  unchangedItems: EffectivePushItem[];
  toUpdateCount: number;
  excludedCount: number;
  unchangedCount: number;
  missingInVault: number;
  foldersToCreate: string[];
  foldersReused: string[];
}

/**
 * Recompute per-item diffs, folder creations, and counts client-side when the user
 * toggles individual item exclusions or name/folder checkboxes on a fetched preview.
 */
export function computeEffectivePushPlan(
  preview: VaultPushPreviewResponse,
  options: {
    updateName: boolean;
    updateFolder: boolean;
    skipOtherFolder: boolean;
    preserveExistingFolder: boolean;
    excludedIds: ReadonlySet<string>;
  },
): EffectivePushPlan {
  const changedItems: EffectivePushItem[] = [];
  const unchangedItems: EffectivePushItem[] = [];
  const createSet = new Set<string>();
  const reuseSet = new Set<string>();
  let toUpdateCount = 0;
  let excludedCount = 0;

  for (const item of preview.items) {
    const categoryFolder = CATEGORY_LABELS[item.category];
    const skipByOther = options.skipOtherFolder && item.category === "other";
    const skipByExisting =
      options.preserveExistingFolder && item.current_folder !== null;
    const shouldAssignFolder =
      options.updateFolder && !skipByOther && !skipByExisting;
    const nameChanged =
      options.updateName && item.current_name !== item.service_name;
    const folderChanged =
      shouldAssignFolder && item.current_folder !== categoryFolder;
    const hasChange = nameChanged || folderChanged;
    const excluded = options.excludedIds.has(item.cipher_id);
    const willUpdate = hasChange && !excluded;

    const effective: EffectivePushItem = {
      item,
      nameChanged,
      folderChanged,
      targetName: options.updateName ? item.service_name : item.current_name,
      targetFolder: shouldAssignFolder ? categoryFolder : item.current_folder,
      hasChange,
      excluded,
      willUpdate,
    };

    if (hasChange) {
      changedItems.push(effective);
      if (willUpdate) {
        toUpdateCount += 1;
        if (folderChanged) {
          if (item.target_folder_exists) {
            reuseSet.add(categoryFolder);
          } else {
            createSet.add(categoryFolder);
          }
        }
      } else {
        excludedCount += 1;
      }
    } else {
      unchangedItems.push(effective);
    }
  }

  return {
    changedItems,
    unchangedItems,
    toUpdateCount,
    excludedCount,
    unchangedCount: unchangedItems.length,
    missingInVault: preview.missing_in_vault,
    foldersToCreate: [...createSet].sort((a, b) => a.localeCompare(b, "ja")),
    foldersReused: [...reuseSet].sort((a, b) => a.localeCompare(b, "ja")),
  };
}
