<script lang="ts">
  import Modal from "./Modal.svelte";
  import {
    ApiError,
    applyVaultPush,
    fetchVaultStatus,
    previewVaultPush,
    type VaultPushApplyResponse,
    type VaultPushPreviewResponse,
    type VaultStatus,
  } from "./api";
  import { CATEGORY_LABELS } from "./services";
  import { computeEffectivePushPlan } from "./vaultPush";
  import { notifyVaultSynced } from "./vaultSync";

  let { onclose }: { onclose: () => void } = $props();

  let status = $state<VaultStatus | undefined>();
  let loadingStatus = $state(true);
  let password = $state("");
  let updateName = $state(true);
  let updateFolder = $state(true);
  let skipOtherFolder = $state(true);
  let preserveExistingFolder = $state(true);
  let excludedIds = $state<string[]>([]);
  let busy = $state<"preview" | "apply" | undefined>();
  let error = $state<string | undefined>();
  let preview = $state<VaultPushPreviewResponse | undefined>();
  let result = $state<VaultPushApplyResponse | undefined>();

  const excludedSet = $derived(new Set(excludedIds));
  const plan = $derived(
    preview
      ? computeEffectivePushPlan(preview, {
          updateName,
          updateFolder,
          skipOtherFolder,
          preserveExistingFolder,
          excludedIds: excludedSet,
        })
      : undefined,
  );
  const optionsValid = $derived(updateName || updateFolder);

  function closeSafely() {
    password = "";
    onclose();
  }

  function resultSummaryTokens(res: VaultPushApplyResponse): string[] {
    const parts = [`更新 ${res.updated} 件`, `スキップ ${res.skipped} 件`];
    if (res.excluded > 0) {
      parts.push(`除外 ${res.excluded} 件`);
    }
    if (res.failed > 0) {
      parts.push(`失敗 ${res.failed} 件`);
    }
    return parts;
  }

  $effect(() => {
    const controller = new AbortController();
    loadingStatus = true;
    fetchVaultStatus(controller.signal)
      .then((next) => {
        status = next;
      })
      .catch((err) => {
        if (err instanceof DOMException && err.name === "AbortError") {
          return;
        }
        error = "Vaultwarden の設定状態を取得できませんでした";
      })
      .finally(() => {
        loadingStatus = false;
      });
    return () => {
      controller.abort();
      password = "";
    };
  });

  function toggleCipher(cipherId: string) {
    if (excludedSet.has(cipherId)) {
      excludedIds = excludedIds.filter((id) => id !== cipherId);
    } else {
      excludedIds = [...excludedIds, cipherId];
    }
  }

  function backToForm() {
    preview = undefined;
    result = undefined;
    error = undefined;
    excludedIds = [];
  }

  async function runPreview(event: SubmitEvent) {
    event.preventDefault();
    if (busy || !password || !optionsValid) {
      return;
    }
    busy = "preview";
    error = undefined;
    result = undefined;
    try {
      const response = await previewVaultPush({
        master_password: password,
        update_name: updateName,
        update_folder: updateFolder,
        skip_other_folder: skipOtherFolder,
        preserve_existing_folder: preserveExistingFolder,
        exclude_cipher_ids: [],
      });
      preview = response;
      excludedIds = [];
    } catch (err) {
      if (err instanceof ApiError && err.code === "vaultwarden_auth") {
        password = "";
      }
      error =
        err instanceof ApiError
          ? err.message
          : "Vaultwarden のプレビュー取得に失敗しました";
    } finally {
      busy = undefined;
    }
  }

  async function runApply() {
    if (
      busy ||
      !password ||
      !optionsValid ||
      !plan ||
      plan.toUpdateCount === 0
    ) {
      return;
    }
    busy = "apply";
    error = undefined;
    try {
      const effectiveExcludedIds = plan.changedItems
        .filter((entry) => entry.excluded)
        .map((entry) => entry.item.cipher_id);
      const response = await applyVaultPush({
        master_password: password,
        update_name: updateName,
        update_folder: updateFolder,
        skip_other_folder: skipOtherFolder,
        preserve_existing_folder: preserveExistingFolder,
        exclude_cipher_ids: effectiveExcludedIds,
      });
      password = "";
      preview = undefined;
      result = response;
      if (response.updated > 0) {
        notifyVaultSynced();
      }
    } catch (err) {
      if (err instanceof ApiError && err.code === "vaultwarden_auth") {
        password = "";
        preview = undefined;
      }
      error =
        err instanceof ApiError
          ? err.message
          : "Vaultwarden への反映に失敗しました";
    } finally {
      busy = undefined;
    }
  }
</script>

<Modal
  title="Vaultwarden へ反映"
  wide
  scrollKey={result ? "result" : preview ? "preview" : "form"}
  onclose={closeSafely}
>
  {#if !preview && !result}
    <p class="desc">
      確定リンク済みアイテムの日本語サービス名とカテゴリ別フォルダのみを
      Vaultwarden へ反映します。パスワード・メモ・URL
      などの暗号文は復号も改変もせず保持します。
    </p>

    {#if loadingStatus}
      <p class="meta">
        <span class="spinner" aria-hidden="true"></span>状態を確認中…
      </p>
    {:else if status}
      <p class="meta">
        確定リンク {status.confirmed_link_count} 件・キャッシュ {status.item_count}
        件
      </p>
    {/if}
  {/if}

  {#if error}
    <div class="error-banner" role="alert">{error}</div>
  {/if}

  {#if !loadingStatus && status && !status.configured}
    <p class="notice">
      サーバーに Vaultwarden API が設定されていません（VAULTWARDEN_URL /
      CLIENT_ID / CLIENT_SECRET）。
    </p>
    <div class="actions">
      <button class="btn" type="button" data-autofocus onclick={closeSafely}>
        閉じる
      </button>
    </div>
  {:else if !loadingStatus && status && status.confirmed_link_count === 0}
    <p class="notice" role="status">
      確定リンク済みの Vaultwarden アイテムがありません。先に「Vaultwarden
      同期」や編集画面で紐付けを確定してください。
    </p>
    <div class="actions">
      <button class="btn" type="button" data-autofocus onclick={closeSafely}>
        閉じる
      </button>
    </div>
  {:else if result}
    <div class="success-banner" role="status">
      <div class="banner-counts">
        <span class="count-token">反映完了:</span>
        {#each resultSummaryTokens(result) as token (token)}
          <span class="count-token">{token}</span>
        {/each}
      </div>
      {#if result.folders_created.length > 0}
        <div class="banner-sub">
          新規フォルダ作成: {result.folders_created.join("、")}
        </div>
      {/if}
      {#if result.folders_reused.length > 0}
        <div class="banner-sub">
          既存フォルダ再利用: {result.folders_reused.join("、")}
        </div>
      {/if}
    </div>

    {#if result.failures.length > 0}
      <div class="failure-section" role="alert">
        <p class="failure-heading">一部のアイテムで更新に失敗しました</p>
        <ul class="failure-list">
          {#each result.failures as fail (fail.cipher_id)}
            <li>
              <span class="failure-name">{fail.service_name}</span>
              <span class="failure-reason">{fail.error}</span>
            </li>
          {/each}
        </ul>
      </div>
    {/if}

    <div class="actions">
      {#if result.failed > 0}
        <button
          class="btn btn-primary"
          type="button"
          data-autofocus
          onclick={backToForm}
        >
          再プレビュー
        </button>
        <button class="btn" type="button" onclick={closeSafely}>
          閉じる
        </button>
      {:else}
        <button
          class="btn btn-primary"
          type="button"
          data-autofocus
          onclick={closeSafely}
        >
          閉じる
        </button>
      {/if}
    </div>
  {:else if preview && plan}
    <fieldset class="options-inline" disabled={busy === "apply"}>
      <legend class="sr-only">反映する項目</legend>
      <label class="check-row">
        <input type="checkbox" bind:checked={updateName} />
        <span>日本語サービス名を反映</span>
      </label>
      <label class="check-row">
        <input type="checkbox" bind:checked={updateFolder} />
        <span>カテゴリ別フォルダを反映</span>
      </label>
    </fieldset>

    {#if updateFolder}
      <fieldset
        class="options-inline options-inline-sub"
        disabled={busy === "apply"}
      >
        <legend class="sr-only">フォルダ保護</legend>
        <label class="check-row">
          <input type="checkbox" bind:checked={skipOtherFolder} />
          <span>「その他」はフォルダ対象外</span>
        </label>
        <label class="check-row">
          <input type="checkbox" bind:checked={preserveExistingFolder} />
          <span>既存フォルダは上書きしない</span>
        </label>
      </fieldset>
    {/if}

    {#if !optionsValid}
      <p class="error-banner" role="alert">
        名前またはフォルダの少なくとも一方を選択してください
      </p>
    {/if}

    <div class="summary-box" role="status">
      <div class="summary-counts">
        <span>更新予定 <strong>{plan.toUpdateCount}</strong> 件</span>
        <span>変更なし {plan.unchangedCount} 件</span>
        {#if plan.excludedCount > 0}
          <span>除外 {plan.excludedCount} 件</span>
        {/if}
        {#if plan.missingInVault > 0}
          <span>Vault 未存在 {plan.missingInVault} 件</span>
        {/if}
      </div>
      {#if plan.foldersToCreate.length > 0}
        <div class="folder-line">
          <span class="folder-tag folder-new">新規作成フォルダ</span>
          <span>{plan.foldersToCreate.join("、")}</span>
        </div>
      {/if}
      {#if plan.foldersReused.length > 0}
        <div class="folder-line">
          <span class="folder-tag">再利用フォルダ</span>
          <span>{plan.foldersReused.join("、")}</span>
        </div>
      {/if}
      {#if plan.changedItems.length > 0}
        <p class="preview-note">
          これはプレビューです（未反映）。下のボタンで Vaultwarden
          へ反映します。
        </p>
      {/if}
    </div>

    {#if plan.changedItems.length === 0}
      <p class="notice" role="status">
        更新が必要なアイテムはありません（すべて最新です）。
      </p>
    {:else}
      <ul class="diff-list">
        {#each plan.changedItems as entry (entry.item.cipher_id)}
          <li class="diff-item" class:excluded={entry.excluded}>
            <label class="diff-check">
              <input
                type="checkbox"
                checked={!entry.excluded}
                disabled={busy === "apply"}
                onchange={() => toggleCipher(entry.item.cipher_id)}
              />
              <span class="diff-body">
                <span class="diff-head">
                  <span class="diff-title">{entry.item.service_name}</span>
                  <span class="cat-badge">
                    {CATEGORY_LABELS[entry.item.category]}
                  </span>
                </span>
                {#if entry.nameChanged}
                  <span class="diff-row">
                    <span class="diff-label">名前</span>
                    <span class="diff-from">{entry.item.current_name}</span>
                    <span class="diff-arrow" aria-hidden="true">→</span>
                    <span class="diff-to">{entry.targetName}</span>
                  </span>
                {/if}
                {#if entry.folderChanged}
                  <span class="diff-row">
                    <span class="diff-label">フォルダ</span>
                    <span class="diff-from">
                      {entry.item.current_folder ?? "なし"}
                    </span>
                    <span class="diff-arrow" aria-hidden="true">→</span>
                    <span class="diff-to">{entry.targetFolder}</span>
                    {#if !entry.item.target_folder_exists}
                      <span class="new-badge">新規</span>
                    {/if}
                  </span>
                {/if}
              </span>
            </label>
          </li>
        {/each}
      </ul>
    {/if}

    {#if plan.unchangedItems.length > 0}
      <details class="unchanged-details">
        <summary>変更なしのアイテム（{plan.unchangedItems.length} 件）</summary>
        <ul class="unchanged-list">
          {#each plan.unchangedItems as entry (entry.item.cipher_id)}
            <li>
              <span>{entry.item.service_name}</span>
              <span class="unchanged-meta">
                {entry.item.current_folder ?? "フォルダなし"}
              </span>
            </li>
          {/each}
        </ul>
      </details>
    {/if}

    <div class="actions actions-sticky">
      {#if plan.changedItems.length > 0}
        <button
          class="btn btn-primary"
          type="button"
          data-autofocus
          disabled={busy === "apply" ||
            !optionsValid ||
            plan.toUpdateCount === 0}
          onclick={runApply}
        >
          {#if busy === "apply"}
            <span class="spinner" aria-hidden="true"></span>反映中…
          {:else}
            {plan.toUpdateCount} 件を反映する
          {/if}
        </button>
        <button
          class="btn"
          type="button"
          disabled={busy === "apply"}
          onclick={backToForm}
        >
          条件に戻る
        </button>
      {:else}
        <button
          class="btn btn-primary"
          type="button"
          data-autofocus
          onclick={closeSafely}
        >
          閉じる
        </button>
        <button class="btn" type="button" onclick={backToForm}>
          条件に戻る
        </button>
      {/if}
    </div>
  {:else if !loadingStatus}
    <form onsubmit={runPreview}>
      <fieldset class="options" disabled={busy === "preview"}>
        <legend>反映する項目</legend>
        <label class="check-row">
          <input type="checkbox" bind:checked={updateName} />
          <span>日本語サービス名を反映</span>
        </label>
        <label class="check-row">
          <input type="checkbox" bind:checked={updateFolder} />
          <span>カテゴリ別フォルダを反映</span>
        </label>
      </fieldset>

      {#if updateFolder}
        <fieldset class="options" disabled={busy === "preview"}>
          <legend>フォルダ保護</legend>
          <label class="check-row">
            <input type="checkbox" bind:checked={skipOtherFolder} />
            <span>「その他」はフォルダ対象外</span>
          </label>
          <label class="check-row">
            <input type="checkbox" bind:checked={preserveExistingFolder} />
            <span>既存フォルダは上書きしない</span>
          </label>
        </fieldset>
      {/if}

      {#if !optionsValid}
        <p class="error-banner" role="alert">
          名前またはフォルダの少なくとも一方を選択してください
        </p>
      {/if}

      <div class="field">
        <label for="vault-push-password">マスターパスワード</label>
        <input
          id="vault-push-password"
          type="password"
          autocomplete="current-password"
          required
          data-autofocus
          disabled={busy === "preview"}
          bind:value={password}
        />
      </div>

      <div class="actions">
        <button
          class="btn btn-primary"
          type="submit"
          disabled={busy === "preview" || !password || !optionsValid}
        >
          {#if busy === "preview"}
            <span class="spinner" aria-hidden="true"></span>プレビュー取得中…
          {:else}
            プレビューを取得
          {/if}
        </button>
        <button
          class="btn"
          type="button"
          disabled={busy === "preview"}
          onclick={closeSafely}
        >
          閉じる
        </button>
      </div>
    </form>
  {/if}
</Modal>

<style lang="sass">
  .sr-only
    position: absolute
    width: 1px
    height: 1px
    overflow: hidden
    clip: rect(0, 0, 0, 0)
    white-space: nowrap

  .desc
    margin: 0 0 var(--sp-2)
    font-size: var(--fs-sm)
    line-height: 1.5

  .meta
    margin: 0 0 var(--sp-3)
    color: var(--c-muted)
    font-size: var(--fs-xs)
    font-variant-numeric: tabular-nums

  .notice
    margin: 0 0 var(--sp-3)
    padding: var(--sp-2)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    color: var(--c-muted)
    font-size: var(--fs-sm)
    line-height: 1.5

  .success-banner
    margin: 0 0 var(--sp-3)
    padding: var(--sp-2) var(--sp-3)
    border: 1px solid var(--c-accent)
    border-radius: var(--radius-sm)
    background: var(--c-accent-subtle)
    color: var(--c-on-surface)
    font-size: var(--fs-sm)
    line-height: 1.5
    font-variant-numeric: tabular-nums

  .banner-sub
    margin-top: var(--sp-1)
    color: var(--c-muted)
    font-size: var(--fs-xs)

  .banner-counts
    display: flex
    flex-wrap: wrap
    gap: var(--sp-1) var(--sp-2)

  .count-token
    white-space: nowrap

  .options, .options-inline
    margin: 0 0 var(--sp-3)
    padding: 0
    border: none

    legend
      margin-bottom: var(--sp-1)
      color: var(--c-muted)
      font-size: var(--fs-xs)

  .options-inline
    display: flex
    flex-wrap: wrap
    gap: var(--sp-2)
    margin-bottom: var(--sp-2)

  .options-inline-sub
    margin-bottom: var(--sp-3)

  .check-row
    display: flex
    align-items: center
    gap: var(--sp-2)
    min-height: 44px
    padding: var(--sp-1) var(--sp-2)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    background: var(--c-surface)
    font-size: var(--fs-sm)
    cursor: pointer

    & + .check-row
      margin-top: var(--sp-2)

    .options-inline &
      flex: 1 1 200px
      min-height: 36px
      margin-top: 0

    input
      width: 18px
      height: 18px
      accent-color: var(--c-accent)
      flex-shrink: 0

  .field
    margin-bottom: var(--sp-3)

    label
      display: block
      margin-bottom: var(--sp-1)
      color: var(--c-muted)
      font-size: var(--fs-xs)

    input
      width: 100%
      min-width: 0
      padding: var(--sp-2)
      border: 1px solid var(--c-border)
      border-radius: var(--radius-sm)
      background: var(--c-surface)
      color: var(--c-on-surface)
      font-size: var(--fs-lg)
      line-height: 1.6

      &:focus
        border-color: var(--c-accent)

  .summary-box
    margin-bottom: var(--sp-3)
    padding: var(--sp-2) var(--sp-3)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-md)
    background: var(--c-surface)
    font-size: var(--fs-sm)

  .summary-counts
    display: flex
    flex-wrap: wrap
    gap: var(--sp-1) var(--sp-3)
    font-variant-numeric: tabular-nums

  .folder-line
    display: flex
    flex-wrap: wrap
    align-items: center
    gap: var(--sp-1) var(--sp-2)
    margin-top: var(--sp-2)
    font-size: var(--fs-xs)
    overflow-wrap: anywhere

  .folder-tag
    display: inline-block
    padding: 2px var(--sp-2)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-full)
    color: var(--c-muted)
    font-size: var(--fs-xs)

    &.folder-new
      border-color: var(--c-accent)
      background: var(--c-accent-subtle)
      color: var(--c-on-surface)

  .preview-note
    margin: var(--sp-2) 0 0
    color: var(--c-muted)
    font-size: var(--fs-xs)
    line-height: 1.5

  .diff-list
    list-style: none
    margin: 0 0 var(--sp-3)
    padding: 0
    display: flex
    flex-direction: column
    gap: var(--sp-2)

  .diff-item
    border: 1px solid var(--c-border)
    border-radius: var(--radius-md)
    background: var(--c-surface)

    &.excluded
      opacity: 0.6

  .diff-check
    display: flex
    align-items: flex-start
    gap: var(--sp-2)
    padding: var(--sp-2) var(--sp-3)
    cursor: pointer

    input
      width: 18px
      height: 18px
      margin-top: 3px
      accent-color: var(--c-accent)
      flex-shrink: 0

  .diff-body
    display: flex
    flex-direction: column
    gap: var(--sp-1)
    min-width: 0
    flex: 1

  .diff-head
    display: flex
    flex-wrap: wrap
    align-items: center
    gap: var(--sp-1) var(--sp-2)

  .diff-title
    font-size: var(--fs-md)
    font-weight: 500
    overflow-wrap: anywhere

  .cat-badge
    padding: 1px var(--sp-2)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-full)
    color: var(--c-muted)
    font-size: var(--fs-xs)

  .diff-row
    display: flex
    flex-wrap: wrap
    align-items: baseline
    gap: var(--sp-1)
    font-size: var(--fs-xs)
    line-height: 1.5
    overflow-wrap: anywhere

  .diff-label
    color: var(--c-muted)
    flex-shrink: 0

  .diff-from
    color: var(--c-muted)
    overflow-wrap: anywhere

  .diff-arrow
    color: var(--c-muted)

  .diff-to
    color: var(--c-on-surface)
    font-weight: 500
    overflow-wrap: anywhere

  .new-badge
    padding: 0 6px
    border: 1px solid var(--c-accent)
    border-radius: var(--radius-full)
    background: var(--c-accent-subtle)
    color: var(--c-on-surface)
    font-size: var(--fs-xs)

  .unchanged-details
    margin-bottom: var(--sp-3)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    padding: var(--sp-2) var(--sp-3)
    font-size: var(--fs-xs)

    summary
      cursor: pointer
      color: var(--c-muted)
      font-weight: 500
      padding: var(--sp-1) 0

  .unchanged-list
    list-style: none
    margin: var(--sp-2) 0 0
    padding: 0
    display: flex
    flex-direction: column
    gap: var(--sp-1)

    li
      display: flex
      flex-wrap: wrap
      justify-content: space-between
      gap: var(--sp-1) var(--sp-2)
      overflow-wrap: anywhere

  .unchanged-meta
    color: var(--c-muted)

  .failure-section
    margin-bottom: var(--sp-3)
    padding: var(--sp-2) var(--sp-3)
    border-radius: var(--radius-sm)
    background: var(--c-danger-subtle)
    color: var(--c-danger)
    font-size: var(--fs-sm)

  .failure-heading
    margin: 0 0 var(--sp-1)
    font-weight: 600

  .failure-list
    margin: 0
    padding-left: var(--sp-4)
    display: flex
    flex-direction: column
    gap: var(--sp-1)
    font-size: var(--fs-xs)

    li
      overflow-wrap: anywhere

  .failure-name
    font-weight: 600
    margin-right: var(--sp-1)

  .actions
    display: flex
    flex-wrap: wrap
    gap: var(--sp-2)

    .btn
      display: inline-flex
      align-items: center
      min-height: 44px

  .actions-sticky
    position: sticky
    bottom: calc(-1 * var(--sp-4))
    margin: var(--sp-3) calc(-1 * var(--sp-4)) calc(-1 * var(--sp-4))
    padding: var(--sp-3) var(--sp-4)
    border-top: 1px solid var(--c-border)
    background: var(--c-surface-raised)
    flex-wrap: nowrap

    .btn
      padding: var(--sp-2) var(--sp-3)
      white-space: nowrap
</style>
