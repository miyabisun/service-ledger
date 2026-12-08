<script lang="ts">
  import Modal from "./Modal.svelte";
  import {
    ApiError,
    fetchVaultStatus,
    syncVaultwarden,
    type VaultStatus,
    type VaultSyncResult,
  } from "./api";
  import { notifyVaultSynced } from "./vaultSync";

  let { onclose }: { onclose: () => void } = $props();

  let status = $state<VaultStatus | undefined>();
  let loadingStatus = $state(true);
  let password = $state("");
  let syncing = $state(false);
  let error = $state<string | undefined>();
  let summary = $state<VaultSyncResult | undefined>();

  function localTime(utc: string): string {
    return new Date(utc).toLocaleString("ja-JP", {
      dateStyle: "medium",
      timeStyle: "short",
    });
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
    return () => controller.abort();
  });

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (syncing || !password) {
      return;
    }
    syncing = true;
    error = undefined;
    summary = undefined;
    const secret = password;
    try {
      const result = await syncVaultwarden(secret);
      password = "";
      summary = result;
      if (status) {
        status = {
          ...status,
          item_count: result.items,
          last_synced_at: result.synced_at,
        };
      }
      notifyVaultSynced();
    } catch (err) {
      error =
        err instanceof ApiError
          ? err.message
          : "Vaultwarden との同期に失敗しました";
    } finally {
      syncing = false;
    }
  }
</script>

<Modal title="Vaultwarden 同期" {onclose}>
  <p class="desc">
    マスターパスワードを一時的に使って、レコード名とオリジン URL
    のみを同期します。パスワードや認証情報は保存されません。
  </p>

  {#if loadingStatus}
    <p class="meta">
      <span class="spinner" aria-hidden="true"></span>状態を確認中…
    </p>
  {:else if status}
    <p class="meta">
      キャッシュ済み {status.item_count} 件{#if status.last_synced_at}
        ・最終同期 {localTime(status.last_synced_at)}{/if}
    </p>
  {/if}

  {#if error}
    <div class="error-banner" role="alert">{error}</div>
  {/if}

  {#if summary}
    <p class="success-banner" role="status">
      同期完了: {summary.items} 件取得（紐付け済み {summary.confirmed} 件・候補 {summary.suggested}
      件）
    </p>
  {/if}

  {#if !loadingStatus && status && !status.configured}
    <p class="notice">
      サーバーに Vaultwarden API が設定されていません（VAULTWARDEN_URL /
      CLIENT_ID / CLIENT_SECRET）。JSON 取り込みでの紐付けは利用できます。
    </p>
    <div class="actions">
      <button class="btn" type="button" data-autofocus onclick={onclose}>
        閉じる
      </button>
    </div>
  {:else if !loadingStatus}
    <form onsubmit={submit}>
      <div class="field">
        <label for="vault-master-password">マスターパスワード</label>
        <input
          id="vault-master-password"
          type="password"
          autocomplete="current-password"
          required
          data-autofocus
          disabled={syncing}
          bind:value={password}
        />
      </div>
      <div class="actions">
        <button
          class="btn btn-primary"
          type="submit"
          disabled={syncing || !password}
        >
          {#if syncing}
            <span class="spinner" aria-hidden="true"></span>同期中…
          {:else}
            同期する
          {/if}
        </button>
        <button class="btn" type="button" disabled={syncing} onclick={onclose}>
          閉じる
        </button>
      </div>
    </form>
  {/if}
</Modal>

<style lang="sass">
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
    padding: var(--sp-2)
    border: 1px solid var(--c-accent)
    border-radius: var(--radius-sm)
    background: var(--c-accent-subtle)
    color: var(--c-on-surface)
    font-size: var(--fs-sm)
    line-height: 1.5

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

  .actions
    display: flex
    flex-wrap: wrap
    gap: var(--sp-2)

    .btn
      display: inline-flex
      align-items: center
      min-height: 44px
</style>
