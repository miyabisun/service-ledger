<script lang="ts">
  import Icon from "../lib/Icon.svelte";
  import Modal from "../lib/Modal.svelte";
  import {
    ApiError,
    confirmVaultLink,
    deleteService,
    fetchService,
    fetchVaultItems,
    unlinkVaultLink,
    updateService,
    type Service,
    type ServiceFields,
    type VaultItemSummary,
  } from "../lib/api";
  import { listHref } from "../lib/listReturn";
  import { navigate } from "../lib/router.svelte";
  import {
    CATEGORY_LABELS,
    displayHost,
    isWebUrl,
    METHOD_LABELS,
    STATUS_LABELS,
    type AddressStatus,
    type Category,
    type ChangeMethod,
  } from "../lib/services";
  import { onVaultSynced } from "../lib/vaultSync";

  let { id }: { id: string } = $props();

  type Form = Omit<ServiceFields, "website_url" | "address_change_url"> & {
    website_url: string;
    address_change_url: string;
  };

  let service = $state<Service | undefined>();
  let form = $state<Form | undefined>();
  let pageState = $state<"loading" | "missing" | "error" | "ready">("loading");
  let saving = $state(false);
  let failure = $state<{ message: string; existingId?: number } | undefined>();
  let confirmDelete = $state(false);
  let trashVaultItems = $state(false);
  let deleteError = $state<string | undefined>();
  let banner = $state<HTMLElement | undefined>();

  // Vaultwarden link management state
  let vaultBusy = $state(false);
  let vaultError = $state<string | undefined>();
  let pickerOpen = $state(false);
  let vaultQuery = $state("");
  let vaultItems = $state<VaultItemSummary[]>([]);
  let loadingVaultItems = $state(false);

  let confirmedLinks = $derived(
    (service?.vault_links ?? []).filter((l) => l.status === "confirmed"),
  );
  let suggestedLinks = $derived(
    (service?.vault_links ?? []).filter((l) => l.status === "suggested"),
  );
  let vaultStatusLabel = $derived(
    confirmedLinks.length > 0
      ? "紐付け済み"
      : suggestedLinks.length > 0
        ? "推論候補あり"
        : "未紐付け",
  );
  let availableVaultItems = $derived(
    vaultItems.filter(
      (item) => !confirmedLinks.some((l) => l.cipher_id === item.cipher_id),
    ),
  );

  const statuses = Object.entries(STATUS_LABELS) as [AddressStatus, string][];
  const methods = Object.entries(METHOD_LABELS) as [ChangeMethod, string][];
  const categories = Object.entries(CATEGORY_LABELS) as [Category, string][];

  let controller: AbortController | undefined;
  let itemsController: AbortController | undefined;

  function localTime(utc: string): string {
    return new Date(utc).toLocaleString("ja-JP", {
      dateStyle: "medium",
      timeStyle: "short",
    });
  }

  async function load(currentId: string) {
    controller?.abort();
    controller = new AbortController();
    pageState = "loading";
    try {
      const loaded = await fetchService(currentId, controller.signal);
      service = loaded;
      form = {
        name: loaded.name,
        website_url: loaded.website_url ?? "",
        address_change_url: loaded.address_change_url ?? "",
        change_method: loaded.change_method,
        address_status: loaded.address_status,
        category: loaded.category,
        source: loaded.source,
        note: loaded.note,
      };
      failure = undefined;
      vaultError = undefined;
      pageState = "ready";
    } catch (error) {
      if (error instanceof DOMException && error.name === "AbortError") {
        return;
      }
      pageState =
        error instanceof ApiError && error.status === 404 ? "missing" : "error";
    }
  }

  $effect(() => {
    void load(id);
    const offSynced = onVaultSynced(() => void load(id));
    return () => {
      controller?.abort();
      itemsController?.abort();
      offSynced();
    };
  });

  $effect(() => {
    // Move focus to a new failure so keyboard and screen reader users hear it.
    if (failure) {
      banner?.focus();
    }
  });

  function explain(error: unknown): { message: string; existingId?: number } {
    if (error instanceof ApiError) {
      return { message: error.message, existingId: error.existingId };
    }
    return {
      message: "保存できませんでした。通信を確認して再試行してください",
    };
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (!service || !form || saving) {
      return;
    }
    saving = true;
    failure = undefined;
    try {
      await updateService(service.id, {
        ...form,
        website_url: form.website_url || null,
        address_change_url: form.address_change_url || null,
      });
      navigate(listHref());
    } catch (error) {
      failure = explain(error);
    } finally {
      saving = false;
    }
  }

  function openDeleteModal() {
    trashVaultItems = false;
    deleteError = undefined;
    confirmDelete = true;
  }

  function closeDeleteModal() {
    if (saving) {
      return;
    }
    confirmDelete = false;
    deleteError = undefined;
  }

  async function remove() {
    if (!service) {
      return;
    }
    saving = true;
    deleteError = undefined;
    try {
      await deleteService(service.id, {
        trashVaultItems: confirmedLinks.length > 0 && trashVaultItems,
      });
      confirmDelete = false;
      navigate(listHref());
    } catch (error) {
      deleteError = explain(error).message;
    } finally {
      saving = false;
    }
  }

  async function loadVaultItems(q: string) {
    itemsController?.abort();
    itemsController = new AbortController();
    loadingVaultItems = true;
    vaultError = undefined;
    try {
      const res = await fetchVaultItems(q, itemsController.signal);
      vaultItems = res.items;
    } catch (error) {
      if (error instanceof DOMException && error.name === "AbortError") {
        return;
      }
      vaultError = explain(error).message;
    } finally {
      loadingVaultItems = false;
    }
  }

  function onPickerToggle(event: Event) {
    const details = event.currentTarget as HTMLDetailsElement;
    pickerOpen = details.open;
    if (pickerOpen) {
      void loadVaultItems(vaultQuery);
    }
  }

  async function confirmLink(cipherId: string) {
    if (!service || vaultBusy) {
      return;
    }
    vaultBusy = true;
    vaultError = undefined;
    try {
      service = await confirmVaultLink(service.id, cipherId);
    } catch (error) {
      vaultError = explain(error).message;
    } finally {
      vaultBusy = false;
    }
  }

  async function unlink(cipherId: string) {
    if (!service || vaultBusy) {
      return;
    }
    vaultBusy = true;
    vaultError = undefined;
    try {
      service = await unlinkVaultLink(service.id, cipherId);
    } catch (error) {
      vaultError = explain(error).message;
    } finally {
      vaultBusy = false;
    }
  }
</script>

<div class="sub-header">
  <h1 class="sub-title">{service ? service.name : "サービスの編集"}</h1>
</div>

<div class="content">
  {#if pageState === "loading"}
    <p class="state">
      <span class="spinner" aria-hidden="true"></span>読み込み中…
    </p>
  {:else if pageState === "missing"}
    <div class="state-wrap">
      <p class="state">サービスが見つかりません</p>
      <a href={listHref()}>一覧へ戻る</a>
    </div>
  {:else if pageState === "error"}
    <div class="state-wrap">
      <p class="state error">読み込みに失敗しました</p>
      <button class="btn" type="button" onclick={() => void load(id)}>
        再試行
      </button>
    </div>
  {:else if service && form}
    <form onsubmit={save}>
      {#if failure}
        <div class="error-banner" role="alert" tabindex="-1" bind:this={banner}>
          {failure.message}
          {#if failure.existingId !== undefined}
            <a href={`/services/${failure.existingId}`}>
              登録済みのサービスを開く
            </a>
          {/if}
        </div>
      {/if}

      <fieldset>
        <legend>登録住所の状態</legend>
        <div class="choices">
          {#each statuses as [value, label] (value)}
            <label class="choice">
              <input
                type="radio"
                name="address_status"
                {value}
                bind:group={form.address_status}
              />
              {label}
            </label>
          {/each}
        </div>
      </fieldset>

      <div class="field">
        <label for="address-change-url">住所変更ページ URL</label>
        <div class="with-link">
          <input
            id="address-change-url"
            type="url"
            inputmode="url"
            placeholder="https://"
            bind:value={form.address_change_url}
          />
          {#if isWebUrl(form.address_change_url)}
            <a
              class="open-link"
              href={form.address_change_url}
              target="_blank"
              rel="noopener noreferrer"
              aria-label="住所変更ページを開く (新しいタブ)"
            >
              開く<Icon name="external-link" />
            </a>
          {/if}
        </div>
      </div>

      <fieldset>
        <legend>変更方法</legend>
        <div class="choices">
          {#each methods as [value, label] (value)}
            <label class="choice">
              <input
                type="radio"
                name="change_method"
                {value}
                bind:group={form.change_method}
              />
              {label}
            </label>
          {/each}
        </div>
      </fieldset>

      <div class="field">
        <label for="name">名前</label>
        <input
          id="name"
          type="text"
          required
          maxlength="200"
          bind:value={form.name}
        />
      </div>

      <div class="field">
        <label for="category">カテゴリ</label>
        <select
          id="category"
          value={form.category}
          onchange={(event) => {
            if (form) {
              form.category = event.currentTarget.value as Category;
            }
          }}
        >
          {#each categories as [value, label] (value)}
            <option {value}>{label}</option>
          {/each}
        </select>
      </div>

      <div class="field">
        <label for="website-url">Web サイト URL</label>
        <div class="with-link">
          <input
            id="website-url"
            type="url"
            inputmode="url"
            placeholder="https://"
            bind:value={form.website_url}
          />
          {#if isWebUrl(form.website_url)}
            <a
              class="open-link"
              href={form.website_url}
              target="_blank"
              rel="noopener noreferrer"
              aria-label="Web サイトを開く (新しいタブ)"
            >
              開く<Icon name="external-link" />
            </a>
          {/if}
        </div>
      </div>

      <div class="field">
        <label for="source">根拠 (どこで見つけたか)</label>
        <input
          id="source"
          type="text"
          required
          maxlength="1000"
          bind:value={form.source}
        />
      </div>

      <div class="field">
        <label for="note">メモ</label>
        <textarea id="note" rows="4" maxlength="10000" bind:value={form.note}
        ></textarea>
      </div>

      <div class="actions">
        <button class="btn btn-primary" type="submit" disabled={saving}>
          保存
        </button>
        <a class="btn" href={listHref()}>キャンセル</a>
      </div>
      <p class="timestamps">
        登録 {localTime(service.created_at)} ・ 更新 {localTime(
          service.updated_at,
        )}
      </p>
    </form>

    <section class="vault-section" aria-label="Vaultwarden 連携">
      <div class="vault-head">
        <h2>Vaultwarden 連携</h2>
        <span
          class="vault-badge"
          data-vault-status={confirmedLinks.length > 0
            ? "confirmed"
            : suggestedLinks.length > 0
              ? "suggested"
              : "unlinked"}
        >
          {vaultStatusLabel}
        </span>
      </div>

      {#if vaultError}
        <div class="error-banner" role="alert">{vaultError}</div>
      {/if}

      {#if confirmedLinks.length > 0}
        <ul class="vault-list">
          {#each confirmedLinks as link (link.cipher_id)}
            <li class="vault-row">
              <div class="vault-row-info">
                <a
                  class="vault-item-link"
                  href={link.url}
                  target="_blank"
                  rel="noopener noreferrer"
                >
                  {link.name}<Icon name="external-link" />
                </a>
                {#if link.uris.length > 0}
                  <span class="vault-host">{displayHost(link.uris[0])}</span>
                {/if}
              </div>
              <div class="vault-row-actions">
                <button
                  class="btn btn-sm"
                  type="button"
                  disabled={vaultBusy}
                  onclick={() => void unlink(link.cipher_id)}
                >
                  解除
                </button>
              </div>
            </li>
          {/each}
        </ul>
      {/if}

      {#if suggestedLinks.length > 0}
        <p class="vault-sublabel">推論候補</p>
        <ul class="vault-list">
          {#each suggestedLinks as link (link.cipher_id)}
            <li class="vault-row">
              <div class="vault-row-info">
                <a
                  class="vault-item-link"
                  href={link.url}
                  target="_blank"
                  rel="noopener noreferrer"
                >
                  {link.name}<Icon name="external-link" />
                </a>
                {#if link.uris.length > 0}
                  <span class="vault-host">{displayHost(link.uris[0])}</span>
                {/if}
              </div>
              <div class="vault-row-actions">
                <button
                  class="btn btn-sm"
                  type="button"
                  disabled={vaultBusy}
                  onclick={() => void confirmLink(link.cipher_id)}
                >
                  確定
                </button>
                <button
                  class="btn btn-sm"
                  type="button"
                  disabled={vaultBusy}
                  onclick={() => void unlink(link.cipher_id)}
                >
                  除外
                </button>
              </div>
            </li>
          {/each}
        </ul>
      {/if}

      {#if confirmedLinks.length === 0 && suggestedLinks.length === 0}
        <p class="vault-empty">
          紐付いている Vaultwarden レコードはありません。
        </p>
      {/if}

      <details class="vault-picker" ontoggle={onPickerToggle}>
        <summary>別の Vaultwarden レコードを手動で紐付ける</summary>
        <div class="vault-picker-body">
          <div class="field">
            <label for="vault-item-search">Vaultwarden レコードを検索</label>
            <input
              id="vault-item-search"
              type="search"
              bind:value={vaultQuery}
              oninput={() => void loadVaultItems(vaultQuery)}
            />
          </div>
          {#if loadingVaultItems}
            <p class="vault-empty">
              <span class="spinner" aria-hidden="true"></span>読み込み中…
            </p>
          {:else if availableVaultItems.length === 0}
            <p class="vault-empty">
              該当するキャッシュ済みレコードがありません。メニューの「Vaultwarden
              同期」から同期してください。
            </p>
          {:else}
            <ul class="vault-list">
              {#each availableVaultItems as item (item.cipher_id)}
                <li class="vault-row">
                  <div class="vault-row-info">
                    <span class="vault-item-name">{item.name}</span>
                    {#if item.uris.length > 0}
                      <span class="vault-host">{displayHost(item.uris[0])}</span
                      >
                    {/if}
                  </div>
                  <div class="vault-row-actions">
                    <button
                      class="btn btn-sm"
                      type="button"
                      disabled={vaultBusy}
                      onclick={() => void confirmLink(item.cipher_id)}
                    >
                      紐付ける
                    </button>
                  </div>
                </li>
              {/each}
            </ul>
          {/if}
        </div>
      </details>
    </section>

    <div class="danger-zone">
      <button
        class="btn btn-quiet-danger"
        type="button"
        disabled={saving}
        onclick={openDeleteModal}
      >
        <Icon name="trash" />削除
      </button>
    </div>
  {/if}
</div>

{#if confirmDelete && service}
  <Modal title="サービスの削除" onclose={closeDeleteModal}>
    {#if deleteError}
      <div class="error-banner" role="alert">{deleteError}</div>
    {/if}
    <p class="confirm-text">
      「{service.name}」を台帳から削除します。元に戻せません。
    </p>
    {#if confirmedLinks.length > 0}
      <div class="vault-trash-box">
        <label class="vault-trash-check">
          <input
            type="checkbox"
            bind:checked={trashVaultItems}
            disabled={saving}
          />
          <span>
            Vaultwarden のレコードもゴミ箱へ移動する（30 日間復元可）
          </span>
        </label>
        <ul class="vault-trash-list">
          {#each confirmedLinks as link (link.cipher_id)}
            <li>{link.name}</li>
          {/each}
        </ul>
      </div>
    {/if}
    <div class="actions">
      <button
        class="btn btn-danger"
        type="button"
        disabled={saving}
        onclick={() => void remove()}
      >
        削除する
      </button>
      <button
        class="btn"
        type="button"
        data-autofocus
        disabled={saving}
        onclick={closeDeleteModal}
      >
        キャンセル
      </button>
    </div>
  </Modal>
{/if}

<style lang="sass">
  .sub-header
    position: sticky
    top: var(--header-h)
    z-index: 9
    display: flex
    align-items: center
    height: var(--subheader-h)
    padding: 0 var(--sp-3)
    background: var(--c-wash-raised)
    border-bottom: 1px solid var(--c-border)

  .sub-title
    margin: 0
    overflow: hidden
    text-overflow: ellipsis
    white-space: nowrap
    font-size: var(--fs-md)
    font-weight: 500
    line-height: 1.2

  form
    display: flex
    flex-direction: column
    gap: var(--sp-4)

  .error-banner
    margin: 0 0 var(--sp-3)

    a
      margin-left: var(--sp-2)
      color: inherit

  fieldset
    margin: 0
    padding: 0
    border: none

  legend, label
    display: block
    margin-bottom: var(--sp-2)
    padding: 0
    color: var(--c-muted)
    font-size: var(--fs-xs)
    line-height: 1.4

  .choices
    display: flex
    flex-wrap: wrap
    gap: var(--sp-2)

  .choice
    display: inline-flex
    align-items: center
    gap: var(--sp-2)
    min-height: 44px
    margin: 0
    padding: var(--sp-2) var(--sp-3)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    background: var(--c-surface-raised)
    color: var(--c-on-surface)
    font-size: var(--fs-md)
    font-weight: 500
    cursor: pointer

    &:hover
      background: var(--c-hover-1)

    &:has(input:checked)
      border-color: var(--c-accent)
      background: var(--c-accent-subtle)

    &:has(input:focus-visible)
      outline: 2px solid var(--c-accent)
      outline-offset: 2px

    input
      margin: 0
      accent-color: var(--c-accent)

  .field
    min-width: 0

  input[type="text"], input[type="url"], input[type="search"], select, textarea
    width: 100%
    min-width: 0
    padding: var(--sp-2)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    background: var(--c-surface)
    color: var(--c-on-surface)
    font: inherit
    font-size: var(--fs-lg)
    line-height: 1.6

    &:focus
      border-color: var(--c-accent)

  select
    min-height: 44px
    cursor: pointer

    option
      background: var(--c-surface-raised)
      color: var(--c-on-surface)

  textarea
    resize: vertical

  .with-link
    display: flex
    gap: var(--sp-2)

  .open-link
    display: inline-flex
    flex-shrink: 0
    align-items: center
    gap: var(--sp-1)
    padding: 0 var(--sp-2)
    color: var(--c-link)
    font-size: var(--fs-sm)
    white-space: nowrap

  .actions
    display: flex
    flex-wrap: wrap
    gap: var(--sp-2)

    .btn
      display: inline-flex
      align-items: center
      min-height: 44px
      text-decoration: none

  .timestamps
    margin: 0
    color: var(--c-muted)
    font-size: var(--fs-xs)

  .vault-section
    margin-top: var(--sp-5)
    padding-top: var(--sp-4)
    border-top: 1px solid var(--c-border)

  .vault-head
    display: flex
    align-items: center
    justify-content: space-between
    gap: var(--sp-2)
    margin-bottom: var(--sp-3)

    h2
      margin: 0
      font-size: var(--fs-md)
      font-weight: 600
      line-height: 1.3

  .vault-badge
    flex-shrink: 0
    padding: 2px var(--sp-2)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-full)
    color: var(--c-muted)
    font-size: var(--fs-xs)
    line-height: 1.4

    &[data-vault-status="suggested"]
      border-color: var(--c-accent)
      background: var(--c-accent-subtle)
      color: var(--c-on-surface)

  .vault-sublabel
    margin: var(--sp-3) 0 var(--sp-2)
    color: var(--c-muted)
    font-size: var(--fs-xs)

  .vault-list
    display: flex
    flex-direction: column
    gap: var(--sp-2)
    margin: 0 0 var(--sp-3)
    padding: 0
    list-style: none

  .vault-row
    display: flex
    flex-wrap: wrap
    align-items: center
    justify-content: space-between
    gap: var(--sp-2)
    padding: var(--sp-2) var(--sp-3)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-md)
    background: var(--c-surface-raised)

  .vault-row-info
    display: flex
    flex: 1
    flex-direction: column
    min-width: 0
    gap: 2px

  .vault-item-link
    display: inline-flex
    align-items: center
    gap: var(--sp-1)
    min-width: 0
    overflow-wrap: anywhere
    color: var(--c-link)
    font-size: var(--fs-sm)
    font-weight: 500
    text-decoration: none

    &:hover
      text-decoration: underline

  .vault-item-name
    overflow-wrap: anywhere
    font-size: var(--fs-sm)
    font-weight: 500

  .vault-host
    color: var(--c-muted)
    font-size: var(--fs-xs)
    overflow-wrap: anywhere

  .vault-row-actions
    display: flex
    flex-shrink: 0
    gap: var(--sp-1)

  .btn-sm
    min-height: 36px
    padding: 6px var(--sp-3)
    font-size: var(--fs-sm)

  .vault-empty
    margin: 0 0 var(--sp-3)
    color: var(--c-muted)
    font-size: var(--fs-sm)

  .vault-picker
    border: 1px solid var(--c-border)
    border-radius: var(--radius-md)
    background: var(--c-surface-raised)
    padding: var(--sp-2) var(--sp-3)

    summary
      cursor: pointer
      font-size: var(--fs-sm)
      font-weight: 500
      min-height: 36px
      display: flex
      align-items: center

  .vault-picker-body
    margin-top: var(--sp-3)
    display: flex
    flex-direction: column
    gap: var(--sp-3)

  .danger-zone
    margin-top: var(--sp-5)
    padding-top: var(--sp-4)
    border-top: 1px solid var(--c-border)

    .btn
      display: inline-flex
      align-items: center
      gap: var(--sp-1)

  .confirm-text
    margin: 0 0 var(--sp-3)
    overflow-wrap: anywhere

  .vault-trash-box
    margin: 0 0 var(--sp-4)
    padding: var(--sp-3)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    background: var(--c-surface)

  .vault-trash-check
    display: flex
    align-items: flex-start
    gap: var(--sp-2)
    margin: 0
    color: var(--c-on-surface)
    font-size: var(--fs-sm)
    line-height: 1.5
    cursor: pointer

    input
      margin-top: 3px
      accent-color: var(--c-danger)

  .vault-trash-list
    margin: var(--sp-2) 0 0
    padding-left: var(--sp-4)
    color: var(--c-muted)
    font-size: var(--fs-xs)
    overflow-wrap: anywhere
</style>
