<script lang="ts">
  import Icon from "./Icon.svelte";
  import Modal from "./Modal.svelte";
  import {
    ApiError,
    confirmVaultLink,
    fetchServices,
    fetchVaultItems,
    fetchVaultStatus,
    unlinkVaultLink,
    type Service,
    type ServiceList,
    type VaultItemSummary,
    type VaultItemsResponse,
    type VaultStatus,
  } from "./api";
  import { CATEGORY_LABELS, displayHost, STATUS_BADGES } from "./services";
  import {
    countForTriageCategory,
    flattenSuggestedLinks,
    parseTriageCategoryFilter,
    TRIAGE_CATEGORY_OPTIONS,
    type TriageCategoryFilter,
  } from "./vaultLinks";
  import { notifyVaultSynced } from "./vaultSync";

  type TabId = "suggested" | "unlinked-services" | "unlinked-vault";

  interface SessionLink {
    serviceId: number;
    serviceName: string;
    cipherId: string;
    itemName: string;
  }

  interface FeedbackMessage {
    text: string;
    undo?: SessionLink;
  }

  let {
    onclose,
    onopenSync,
    onopenPush,
  }: {
    onclose: () => void;
    onopenSync?: () => void;
    onopenPush?: () => void;
  } = $props();

  const TAB_ORDER: readonly TabId[] = [
    "suggested",
    "unlinked-services",
    "unlinked-vault",
  ];

  let activeTab = $state<TabId>("suggested");
  let tabSuggestedBtn = $state<HTMLButtonElement | undefined>();
  let tabUnlinkedServicesBtn = $state<HTMLButtonElement | undefined>();
  let tabUnlinkedVaultBtn = $state<HTMLButtonElement | undefined>();

  function focusTabButton(tab: TabId) {
    if (tab === "suggested") {
      tabSuggestedBtn?.focus();
    } else if (tab === "unlinked-services") {
      tabUnlinkedServicesBtn?.focus();
    } else {
      tabUnlinkedVaultBtn?.focus();
    }
  }

  let status = $state<VaultStatus | undefined>();
  let loadingStatus = $state(true);
  let statusError = $state<string | undefined>();

  // Tab 1: Suggested links
  let suggestedQuery = $state("");
  let suggestedCategory = $state<TriageCategoryFilter>("");
  let suggestedResult = $state<ServiceList | undefined>();
  let loadingSuggested = $state(false);
  let suggestedError = $state<string | undefined>();

  // Tab 2: Unlinked services
  let unlinkedQuery = $state("");
  let unlinkedCategory = $state<TriageCategoryFilter>("");
  let unlinkedResult = $state<ServiceList | undefined>();
  let loadingUnlinked = $state(false);
  let unlinkedError = $state<string | undefined>();
  let expandedServiceId = $state<number | undefined>();
  let itemPickerQuery = $state("");
  let pickerVaultItems = $state<VaultItemSummary[]>([]);
  let loadingPickerItems = $state(false);
  let pickerError = $state<string | undefined>();
  let sessionLinkedByService = $state<Record<number, SessionLink>>({});

  // Tab 3: Unlinked Vaultwarden items
  let vaultQuery = $state("");
  let excludeNonServices = $state(true);
  let vaultResult = $state<VaultItemsResponse | undefined>();
  let loadingVault = $state(false);
  let vaultError = $state<string | undefined>();
  let expandedCipherId = $state<string | undefined>();
  let servicePickerQuery = $state("");
  let pickerServices = $state<Service[]>([]);
  let loadingPickerServices = $state(false);
  let servicePickerError = $state<string | undefined>();
  let sessionLinkedByCipher = $state<Record<string, SessionLink>>({});

  // Shared mutation state
  let busyKey = $state<string | undefined>();
  let actionError = $state<string | undefined>();
  let feedback = $state<FeedbackMessage | undefined>();

  let suggestedEntries = $derived(
    suggestedResult ? flattenSuggestedLinks(suggestedResult.services) : [],
  );
  let hasCachedVault = $derived((status?.item_count ?? 0) > 0);
  let suggestedBadgeCount = $derived(
    status?.suggested_link_count ?? suggestedEntries.length,
  );
  let unlinkedServiceBadgeCount = $derived(
    status?.unlinked_service_count ?? unlinkedResult?.services.length ?? 0,
  );
  let unlinkedVaultBadgeCount = $derived(
    status?.unlinked_item_count ?? vaultResult?.total_count ?? 0,
  );

  let suggestedController: AbortController | undefined;
  let unlinkedController: AbortController | undefined;
  let vaultController: AbortController | undefined;
  let pickerController: AbortController | undefined;

  function explain(error: unknown, fallback: string): string {
    return error instanceof ApiError ? error.message : fallback;
  }

  async function refreshStatus(
    signal?: AbortSignal,
  ): Promise<VaultStatus | undefined> {
    try {
      const next = await fetchVaultStatus(signal);
      status = next;
      statusError = undefined;
      return next;
    } catch (err) {
      if (err instanceof DOMException && err.name === "AbortError") {
        return undefined;
      }
      statusError = explain(err, "Vaultwarden の状態を取得できませんでした");
      return undefined;
    }
  }

  async function loadSuggested() {
    suggestedController?.abort();
    suggestedController = new AbortController();
    loadingSuggested = true;
    suggestedError = undefined;
    try {
      const cat = parseTriageCategoryFilter(suggestedCategory);
      suggestedResult = await fetchServices(
        {
          q: suggestedQuery,
          status: "",
          category: cat.category,
          categoryGroup: cat.categoryGroup,
          vaultLink: "suggested",
        },
        suggestedController.signal,
      );
    } catch (err) {
      if (err instanceof DOMException && err.name === "AbortError") {
        return;
      }
      suggestedError = explain(err, "候補リンクの読み込みに失敗しました");
    } finally {
      loadingSuggested = false;
    }
  }

  async function loadUnlinkedServices() {
    unlinkedController?.abort();
    unlinkedController = new AbortController();
    loadingUnlinked = true;
    unlinkedError = undefined;
    try {
      const cat = parseTriageCategoryFilter(unlinkedCategory);
      unlinkedResult = await fetchServices(
        {
          q: unlinkedQuery,
          status: "",
          category: cat.category,
          categoryGroup: cat.categoryGroup,
          vaultLink: "unlinked",
        },
        unlinkedController.signal,
      );
    } catch (err) {
      if (err instanceof DOMException && err.name === "AbortError") {
        return;
      }
      unlinkedError = explain(err, "未リンクサービスの読み込みに失敗しました");
    } finally {
      loadingUnlinked = false;
    }
  }

  async function loadUnlinkedVaultItems() {
    vaultController?.abort();
    vaultController = new AbortController();
    loadingVault = true;
    vaultError = undefined;
    try {
      vaultResult = await fetchVaultItems(
        {
          q: vaultQuery,
          unlinkedOnly: true,
          excludeNonServices,
        },
        vaultController.signal,
      );
    } catch (err) {
      if (err instanceof DOMException && err.name === "AbortError") {
        return;
      }
      vaultError = explain(
        err,
        "未リンク Vaultwarden アイテムの読み込みに失敗しました",
      );
    } finally {
      loadingVault = false;
    }
  }

  async function loadPickerVaultItems(q: string) {
    pickerController?.abort();
    pickerController = new AbortController();
    loadingPickerItems = true;
    pickerError = undefined;
    try {
      const res = await fetchVaultItems({ q }, pickerController.signal);
      pickerVaultItems = res.items;
    } catch (err) {
      if (err instanceof DOMException && err.name === "AbortError") {
        return;
      }
      pickerError = explain(err, "Vaultwarden アイテムを検索できませんでした");
    } finally {
      loadingPickerItems = false;
    }
  }

  async function loadPickerServices(q: string) {
    pickerController?.abort();
    pickerController = new AbortController();
    loadingPickerServices = true;
    servicePickerError = undefined;
    try {
      const res = await fetchServices(
        { q, status: "" },
        pickerController.signal,
      );
      pickerServices = res.services;
    } catch (err) {
      if (err instanceof DOMException && err.name === "AbortError") {
        return;
      }
      servicePickerError = explain(err, "サービスを検索できませんでした");
    } finally {
      loadingPickerServices = false;
    }
  }

  async function initLoad() {
    const controller = new AbortController();
    loadingStatus = true;
    const next = await refreshStatus(controller.signal);
    loadingStatus = false;
    if (next && next.item_count > 0) {
      void loadSuggested();
    }
  }

  $effect(() => {
    void initLoad();
    return () => {
      suggestedController?.abort();
      unlinkedController?.abort();
      vaultController?.abort();
      pickerController?.abort();
    };
  });

  function selectTab(tab: TabId) {
    if (activeTab === tab) {
      return;
    }
    activeTab = tab;
    actionError = undefined;
    expandedServiceId = undefined;
    expandedCipherId = undefined;
    sessionLinkedByService = {};
    sessionLinkedByCipher = {};
    if (!hasCachedVault) {
      return;
    }
    if (tab === "suggested") {
      void loadSuggested();
    } else if (tab === "unlinked-services") {
      void loadUnlinkedServices();
    } else {
      void loadUnlinkedVaultItems();
    }
  }

  function onTabKeydown(event: KeyboardEvent, current: TabId) {
    const index = TAB_ORDER.indexOf(current);
    let nextIndex = -1;
    if (event.key === "ArrowRight") {
      nextIndex = (index + 1) % TAB_ORDER.length;
    } else if (event.key === "ArrowLeft") {
      nextIndex = (index - 1 + TAB_ORDER.length) % TAB_ORDER.length;
    } else if (event.key === "Home") {
      nextIndex = 0;
    } else if (event.key === "End") {
      nextIndex = TAB_ORDER.length - 1;
    }
    if (nextIndex >= 0) {
      event.preventDefault();
      const nextTab = TAB_ORDER[nextIndex];
      selectTab(nextTab);
      focusTabButton(nextTab);
    }
  }

  let suggestedTimer: number | undefined;
  function scheduleSuggestedLoad() {
    window.clearTimeout(suggestedTimer);
    suggestedTimer = window.setTimeout(() => void loadSuggested(), 150);
  }

  let unlinkedTimer: number | undefined;
  function scheduleUnlinkedLoad() {
    window.clearTimeout(unlinkedTimer);
    unlinkedTimer = window.setTimeout(() => void loadUnlinkedServices(), 150);
  }

  let vaultTimer: number | undefined;
  function scheduleVaultLoad() {
    window.clearTimeout(vaultTimer);
    vaultTimer = window.setTimeout(() => void loadUnlinkedVaultItems(), 150);
  }

  let pickerTimer: number | undefined;
  function scheduleItemPickerLoad(q: string) {
    window.clearTimeout(pickerTimer);
    pickerTimer = window.setTimeout(() => void loadPickerVaultItems(q), 150);
  }

  function scheduleServicePickerLoad(q: string) {
    window.clearTimeout(pickerTimer);
    pickerTimer = window.setTimeout(() => void loadPickerServices(q), 150);
  }

  async function handleConfirmSuggestion(
    service: Service,
    cipherId: string,
    itemName: string,
  ) {
    const key = `confirm:${service.id}:${cipherId}`;
    if (busyKey) {
      return;
    }
    busyKey = key;
    actionError = undefined;
    try {
      await confirmVaultLink(service.id, cipherId);
      notifyVaultSynced();
      await Promise.all([refreshStatus(), loadSuggested()]);
      feedback = {
        text: `「${service.name}」と「${itemName}」の紐付けを確定しました`,
        undo: {
          serviceId: service.id,
          serviceName: service.name,
          cipherId,
          itemName,
        },
      };
    } catch (err) {
      actionError = explain(err, "候補リンクの確定に失敗しました");
    } finally {
      busyKey = undefined;
    }
  }

  async function handleRejectSuggestion(
    service: Service,
    cipherId: string,
    itemName: string,
  ) {
    const key = `reject:${service.id}:${cipherId}`;
    if (busyKey) {
      return;
    }
    busyKey = key;
    actionError = undefined;
    try {
      await unlinkVaultLink(service.id, cipherId);
      notifyVaultSynced();
      await Promise.all([refreshStatus(), loadSuggested()]);
      feedback = {
        text: `「${service.name}」の候補「${itemName}」を却下しました`,
      };
    } catch (err) {
      actionError = explain(err, "候補リンクの却下に失敗しました");
    } finally {
      busyKey = undefined;
    }
  }

  async function handleUndoFeedback(target: SessionLink) {
    const key = `undo:${target.serviceId}:${target.cipherId}`;
    if (busyKey) {
      return;
    }
    busyKey = key;
    actionError = undefined;
    try {
      await unlinkVaultLink(target.serviceId, target.cipherId);
      notifyVaultSynced();
      await refreshStatus();
      if (activeTab === "suggested") {
        await loadSuggested();
      } else if (activeTab === "unlinked-services") {
        await loadUnlinkedServices();
      } else {
        await loadUnlinkedVaultItems();
      }
      feedback = {
        text: `「${target.serviceName}」と「${target.itemName}」の紐付けを解除しました`,
      };
    } catch (err) {
      actionError = explain(err, "紐付けの解除に失敗しました");
    } finally {
      busyKey = undefined;
    }
  }

  function toggleServicePicker(service: Service) {
    if (expandedServiceId === service.id) {
      expandedServiceId = undefined;
      return;
    }
    expandedServiceId = service.id;
    itemPickerQuery = "";
    pickerError = undefined;
    void loadPickerVaultItems("");
  }

  async function handleLinkServiceToItem(
    service: Service,
    item: VaultItemSummary,
  ) {
    const key = `link-svc:${service.id}:${item.cipher_id}`;
    if (busyKey) {
      return;
    }
    busyKey = key;
    actionError = undefined;
    try {
      await confirmVaultLink(service.id, item.cipher_id);
      notifyVaultSynced();
      await refreshStatus();
      expandedServiceId = undefined;
      sessionLinkedByService = {
        ...sessionLinkedByService,
        [service.id]: {
          serviceId: service.id,
          serviceName: service.name,
          cipherId: item.cipher_id,
          itemName: item.name,
        },
      };
      feedback = {
        text: `「${service.name}」に「${item.name}」を紐付けました`,
      };
    } catch (err) {
      actionError = explain(err, "手動紐付けに失敗しました");
    } finally {
      busyKey = undefined;
    }
  }

  async function handleUnlinkFromServiceRow(link: SessionLink) {
    const key = `unlink-svc:${link.serviceId}:${link.cipherId}`;
    if (busyKey) {
      return;
    }
    busyKey = key;
    actionError = undefined;
    try {
      await unlinkVaultLink(link.serviceId, link.cipherId);
      notifyVaultSynced();
      await refreshStatus();
      const next = { ...sessionLinkedByService };
      delete next[link.serviceId];
      sessionLinkedByService = next;
      feedback = {
        text: `「${link.serviceName}」と「${link.itemName}」の紐付けを解除しました`,
      };
    } catch (err) {
      actionError = explain(err, "紐付けの解除に失敗しました");
    } finally {
      busyKey = undefined;
    }
  }

  function toggleVaultPicker(item: VaultItemSummary) {
    if (expandedCipherId === item.cipher_id) {
      expandedCipherId = undefined;
      return;
    }
    expandedCipherId = item.cipher_id;
    servicePickerQuery = "";
    servicePickerError = undefined;
    void loadPickerServices("");
  }

  async function handleLinkVaultToService(
    item: VaultItemSummary,
    service: Service,
  ) {
    const key = `link-item:${item.cipher_id}:${service.id}`;
    if (busyKey) {
      return;
    }
    busyKey = key;
    actionError = undefined;
    try {
      await confirmVaultLink(service.id, item.cipher_id);
      notifyVaultSynced();
      await refreshStatus();
      expandedCipherId = undefined;
      sessionLinkedByCipher = {
        ...sessionLinkedByCipher,
        [item.cipher_id]: {
          serviceId: service.id,
          serviceName: service.name,
          cipherId: item.cipher_id,
          itemName: item.name,
        },
      };
      feedback = {
        text: `「${item.name}」を「${service.name}」へ紐付けました`,
      };
    } catch (err) {
      actionError = explain(err, "サービスへの紐付けに失敗しました");
    } finally {
      busyKey = undefined;
    }
  }

  async function handleUnlinkFromVaultRow(link: SessionLink) {
    const key = `unlink-item:${link.cipherId}:${link.serviceId}`;
    if (busyKey) {
      return;
    }
    busyKey = key;
    actionError = undefined;
    try {
      await unlinkVaultLink(link.serviceId, link.cipherId);
      notifyVaultSynced();
      await refreshStatus();
      const next = { ...sessionLinkedByCipher };
      delete next[link.cipherId];
      sessionLinkedByCipher = next;
      feedback = {
        text: `「${link.itemName}」と「${link.serviceName}」の紐付けを解除しました`,
      };
    } catch (err) {
      actionError = explain(err, "紐付けの解除に失敗しました");
    } finally {
      busyKey = undefined;
    }
  }

  function openSync() {
    onclose();
    onopenSync?.();
  }

  function openPush() {
    onclose();
    onopenPush?.();
  }
</script>

<Modal title="Vaultwarden 紐付け整理" wide scrollKey={activeTab} {onclose}>
  {#if loadingStatus}
    <p class="state">
      <span class="spinner" aria-hidden="true"></span>状態を確認中…
    </p>
  {:else if statusError}
    <div class="error-banner" role="alert">{statusError}</div>
    <div class="actions">
      <button
        class="btn"
        type="button"
        data-autofocus
        onclick={() => void initLoad()}
      >
        再試行
      </button>
      <button class="btn" type="button" onclick={onclose}>閉じる</button>
    </div>
  {:else if status && !hasCachedVault}
    <p class="notice" role="status">
      Vaultwarden のレコードがまだ同期されていません。先に「Vaultwarden
      同期」を実行すると、候補リンクの一括確認と未リンク項目の紐付け整理ができます。
    </p>
    {#if !status.configured}
      <p class="hint-text">
        サーバーに Vaultwarden API が設定されていません。Bitwarden JSON
        取り込みでキャッシュされたレコードがある場合もここから整理できます。
      </p>
    {/if}
    <div class="actions">
      {#if status.configured && onopenSync}
        <button
          class="btn btn-primary"
          type="button"
          data-autofocus
          onclick={openSync}
        >
          Vaultwarden 同期
        </button>
      {/if}
      <button
        class="btn"
        type="button"
        data-autofocus={!status.configured || !onopenSync ? true : undefined}
        onclick={onclose}
      >
        閉じる
      </button>
    </div>
  {:else if status}
    <div class="summary-bar" aria-label="Vaultwarden 紐付けサマリー">
      <span class="summary-token">
        確定リンク <strong>{status.confirmed_link_count}</strong> 件
      </span>
      <span class="summary-token">
        キャッシュ {status.item_count} 件
      </span>
    </div>

    <div class="tabs" role="tablist" aria-label="紐付け整理の切り替え">
      <button
        id="tab-suggested"
        class="tab"
        type="button"
        role="tab"
        aria-label={`候補リンク ${suggestedBadgeCount} 件`}
        aria-selected={activeTab === "suggested"}
        aria-controls="panel-suggested"
        tabindex={activeTab === "suggested" ? 0 : -1}
        data-autofocus
        bind:this={tabSuggestedBtn}
        onclick={() => selectTab("suggested")}
        onkeydown={(e) => onTabKeydown(e, "suggested")}
      >
        <span class="tab-label" aria-hidden="true">候補リンク</span>
        <span class="tab-count" aria-hidden="true"
          >{suggestedBadgeCount} 件</span
        >
      </button>
      <button
        id="tab-unlinked-services"
        class="tab"
        type="button"
        role="tab"
        aria-label={`未リンクサービス ${unlinkedServiceBadgeCount} 件`}
        aria-selected={activeTab === "unlinked-services"}
        aria-controls="panel-unlinked-services"
        tabindex={activeTab === "unlinked-services" ? 0 : -1}
        bind:this={tabUnlinkedServicesBtn}
        onclick={() => selectTab("unlinked-services")}
        onkeydown={(e) => onTabKeydown(e, "unlinked-services")}
      >
        <span class="tab-label" aria-hidden="true">未リンク<wbr />サービス</span
        >
        <span class="tab-count" aria-hidden="true"
          >{unlinkedServiceBadgeCount} 件</span
        >
      </button>
      <button
        id="tab-unlinked-vault"
        class="tab"
        type="button"
        role="tab"
        aria-label={`未リンク Vault ${unlinkedVaultBadgeCount} 件`}
        aria-selected={activeTab === "unlinked-vault"}
        aria-controls="panel-unlinked-vault"
        tabindex={activeTab === "unlinked-vault" ? 0 : -1}
        bind:this={tabUnlinkedVaultBtn}
        onclick={() => selectTab("unlinked-vault")}
        onkeydown={(e) => onTabKeydown(e, "unlinked-vault")}
      >
        <span class="tab-label" aria-hidden="true">未リンク <wbr />Vault</span>
        <span class="tab-count" aria-hidden="true"
          >{unlinkedVaultBadgeCount} 件</span
        >
      </button>
    </div>

    {#if actionError}
      <div class="error-banner" role="alert">{actionError}</div>
    {/if}

    {#if feedback}
      <div class="feedback-banner" role="status">
        <span class="feedback-text">{feedback.text}</span>
        {#if feedback.undo}
          {@const undoTarget = feedback.undo}
          <button
            class="btn btn-sm"
            type="button"
            disabled={busyKey !== undefined}
            onclick={() => void handleUndoFeedback(undoTarget)}
          >
            解除
          </button>
        {/if}
      </div>
    {/if}

    {#if activeTab === "suggested"}
      <div
        id="panel-suggested"
        class="panel"
        role="tabpanel"
        aria-labelledby="tab-suggested"
      >
        <div class="filter-row">
          <div class="field">
            <label for="triage-suggested-q">サービスを検索</label>
            <input
              id="triage-suggested-q"
              type="search"
              bind:value={suggestedQuery}
              oninput={scheduleSuggestedLoad}
            />
          </div>
          <div class="field">
            <label for="triage-suggested-cat">カテゴリ</label>
            <select
              id="triage-suggested-cat"
              value={suggestedCategory}
              onchange={(e) => {
                suggestedCategory = e.currentTarget
                  .value as TriageCategoryFilter;
                void loadSuggested();
              }}
            >
              {#each TRIAGE_CATEGORY_OPTIONS as opt (opt.value)}
                <option value={opt.value}>
                  {opt.label}{suggestedResult
                    ? ` (${countForTriageCategory(suggestedResult.category_counts, opt.value)})`
                    : ""}
                </option>
              {/each}
            </select>
          </div>
        </div>

        {#if loadingSuggested && !suggestedResult}
          <p class="state">
            <span class="spinner" aria-hidden="true"></span>読み込み中…
          </p>
        {:else if suggestedError}
          <div class="error-banner" role="alert">{suggestedError}</div>
          <button
            class="btn"
            type="button"
            onclick={() => void loadSuggested()}
          >
            再試行
          </button>
        {:else if suggestedEntries.length === 0}
          <p class="notice" role="status">
            {suggestedQuery.trim() || suggestedCategory
              ? "条件に一致する候補リンクがありません。"
              : "推論候補のリンクはありません。"}
          </p>
        {:else}
          <ul class="item-list">
            {#each suggestedEntries as entry (entry.key)}
              {@const host = displayHost(entry.link.uris[0] ?? null)}
              <li class="item-card">
                <div class="item-main">
                  <div class="item-info">
                    <div class="item-head">
                      <span class="item-title">{entry.service.name}</span>
                      <span class="cat-badge">
                        {CATEGORY_LABELS[entry.service.category]}
                      </span>
                      <span
                        class="status-badge"
                        data-status={entry.service.address_status}
                      >
                        {STATUS_BADGES[entry.service.address_status]}
                      </span>
                    </div>
                    <div class="item-sub">
                      <span class="sub-label">候補:</span>
                      <a
                        class="ext-link"
                        href={entry.link.url}
                        target="_blank"
                        rel="noopener noreferrer"
                      >
                        <span>{entry.link.name}</span>
                        <Icon name="external-link" />
                      </a>
                      {#if host}
                        <span class="host">{host}</span>
                      {/if}
                    </div>
                  </div>
                  <div class="item-actions">
                    <button
                      class="btn btn-sm"
                      type="button"
                      disabled={busyKey !== undefined}
                      onclick={() =>
                        void handleConfirmSuggestion(
                          entry.service,
                          entry.link.cipher_id,
                          entry.link.name,
                        )}
                    >
                      確定
                    </button>
                    <button
                      class="btn btn-sm"
                      type="button"
                      disabled={busyKey !== undefined}
                      onclick={() =>
                        void handleRejectSuggestion(
                          entry.service,
                          entry.link.cipher_id,
                          entry.link.name,
                        )}
                    >
                      却下
                    </button>
                  </div>
                </div>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    {:else if activeTab === "unlinked-services"}
      <div
        id="panel-unlinked-services"
        class="panel"
        role="tabpanel"
        aria-labelledby="tab-unlinked-services"
      >
        <div class="filter-row">
          <div class="field">
            <label for="triage-unlinked-q">未リンクサービスを検索</label>
            <input
              id="triage-unlinked-q"
              type="search"
              bind:value={unlinkedQuery}
              oninput={scheduleUnlinkedLoad}
            />
          </div>
          <div class="field">
            <label for="triage-unlinked-cat">カテゴリ</label>
            <select
              id="triage-unlinked-cat"
              value={unlinkedCategory}
              onchange={(e) => {
                unlinkedCategory = e.currentTarget
                  .value as TriageCategoryFilter;
                expandedServiceId = undefined;
                void loadUnlinkedServices();
              }}
            >
              {#each TRIAGE_CATEGORY_OPTIONS as opt (opt.value)}
                <option value={opt.value}>
                  {opt.label}{unlinkedResult
                    ? ` (${countForTriageCategory(unlinkedResult.category_counts, opt.value)})`
                    : ""}
                </option>
              {/each}
            </select>
          </div>
        </div>

        {#if loadingUnlinked && !unlinkedResult}
          <p class="state">
            <span class="spinner" aria-hidden="true"></span>読み込み中…
          </p>
        {:else if unlinkedError}
          <div class="error-banner" role="alert">{unlinkedError}</div>
          <button
            class="btn"
            type="button"
            onclick={() => void loadUnlinkedServices()}
          >
            再試行
          </button>
        {:else if !unlinkedResult || unlinkedResult.services.length === 0}
          <p class="notice" role="status">
            {unlinkedQuery.trim() || unlinkedCategory
              ? "条件に一致する未リンクサービスがありません。"
              : "未リンクのサービスはありません。"}
          </p>
        {:else}
          <ul class="item-list">
            {#each unlinkedResult.services as service (service.id)}
              {@const host = displayHost(service.website_url)}
              {@const linked = sessionLinkedByService[service.id]}
              {@const isExpanded = expandedServiceId === service.id}
              <li class="item-card">
                <div class="item-main">
                  <div class="item-info">
                    <div class="item-head">
                      <span class="item-title">{service.name}</span>
                      <span class="cat-badge">
                        {CATEGORY_LABELS[service.category]}
                      </span>
                      <span
                        class="status-badge"
                        data-status={service.address_status}
                      >
                        {STATUS_BADGES[service.address_status]}
                      </span>
                    </div>
                    {#if linked}
                      <div class="item-sub">
                        <span class="linked-badge">紐付け済み</span>
                        <span class="linked-target">{linked.itemName}</span>
                      </div>
                    {:else if host}
                      <div class="item-sub">
                        <span class="host">{host}</span>
                      </div>
                    {/if}
                  </div>
                  <div class="item-actions">
                    {#if linked}
                      <button
                        class="btn btn-sm"
                        type="button"
                        disabled={busyKey !== undefined}
                        onclick={() => void handleUnlinkFromServiceRow(linked)}
                      >
                        解除
                      </button>
                    {:else}
                      <button
                        class="btn btn-sm"
                        type="button"
                        aria-expanded={isExpanded}
                        onclick={() => toggleServicePicker(service)}
                      >
                        {isExpanded ? "閉じる" : "紐付け先を選ぶ"}
                      </button>
                    {/if}
                  </div>
                </div>

                {#if isExpanded && !linked}
                  <div class="inline-picker">
                    <div class="field">
                      <label for={`pick-vault-${service.id}`}>
                        キャッシュ済み Vaultwarden アイテムを検索
                      </label>
                      <input
                        id={`pick-vault-${service.id}`}
                        type="search"
                        bind:value={itemPickerQuery}
                        oninput={() => scheduleItemPickerLoad(itemPickerQuery)}
                      />
                    </div>
                    {#if loadingPickerItems}
                      <p class="picker-empty">
                        <span class="spinner" aria-hidden="true"></span>検索中…
                      </p>
                    {:else if pickerError}
                      <p class="error-banner" role="alert">{pickerError}</p>
                    {:else if pickerVaultItems.length === 0}
                      <p class="picker-empty">
                        一致するキャッシュ済みアイテムがありません。
                      </p>
                    {:else}
                      <ul class="picker-list">
                        {#each pickerVaultItems.slice(0, 20) as item (item.cipher_id)}
                          {@const itemHost = displayHost(item.uris[0] ?? null)}
                          <li class="picker-row">
                            <div class="picker-info">
                              <span class="picker-name">{item.name}</span>
                              {#if itemHost}
                                <span class="host">{itemHost}</span>
                              {/if}
                            </div>
                            <button
                              class="btn btn-sm"
                              type="button"
                              disabled={busyKey !== undefined}
                              onclick={() =>
                                void handleLinkServiceToItem(service, item)}
                            >
                              紐付ける
                            </button>
                          </li>
                        {/each}
                      </ul>
                      {#if pickerVaultItems.length > 20}
                        <p class="picker-hint">
                          先頭 20 件を表示しています（全 {pickerVaultItems.length}
                          件）。検索語で絞り込んでください。
                        </p>
                      {/if}
                    {/if}
                  </div>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    {:else}
      <div
        id="panel-unlinked-vault"
        class="panel"
        role="tabpanel"
        aria-labelledby="tab-unlinked-vault"
      >
        <div class="vault-filter-stack">
          <div class="field">
            <label for="triage-vault-q">未リンク Vault アイテムを検索</label>
            <input
              id="triage-vault-q"
              type="search"
              bind:value={vaultQuery}
              oninput={scheduleVaultLoad}
            />
          </div>
          <label class="check-row">
            <input
              type="checkbox"
              bind:checked={excludeNonServices}
              onchange={() => {
                expandedCipherId = undefined;
                void loadUnlinkedVaultItems();
              }}
            />
            <span class="check-label">
              非サービス項目を除外（ローカル IP・開発用トークン等）
              {#if vaultResult && (vaultResult.non_service_count ?? 0) > 0}
                <span class="check-count">
                  {excludeNonServices
                    ? `除外 ${vaultResult.excluded_non_service_count ?? 0} 件`
                    : `該当 ${vaultResult.non_service_count ?? 0} 件`}
                </span>
              {/if}
            </span>
          </label>
        </div>

        {#if loadingVault && !vaultResult}
          <p class="state">
            <span class="spinner" aria-hidden="true"></span>読み込み中…
          </p>
        {:else if vaultError}
          <div class="error-banner" role="alert">{vaultError}</div>
          <button
            class="btn"
            type="button"
            onclick={() => void loadUnlinkedVaultItems()}
          >
            再試行
          </button>
        {:else if !vaultResult || vaultResult.items.length === 0}
          <p class="notice" role="status">
            {#if vaultQuery.trim()}
              条件に一致する未リンク Vaultwarden アイテムがありません。
            {:else if excludeNonServices && (vaultResult?.excluded_non_service_count ?? 0) > 0}
              主要な未リンク Web サービス候補はありません（非サービス項目
              {vaultResult?.excluded_non_service_count} 件を除外中）。
            {:else}
              未リンクの Vaultwarden アイテムはありません。
            {/if}
          </p>
        {:else}
          <ul class="item-list">
            {#each vaultResult.items as item (item.cipher_id)}
              {@const host = displayHost(item.uris[0] ?? null)}
              {@const linked = sessionLinkedByCipher[item.cipher_id]}
              {@const isExpanded = expandedCipherId === item.cipher_id}
              <li class="item-card">
                <div class="item-main">
                  <div class="item-info">
                    <div class="item-head">
                      <a
                        class="ext-link item-title-link"
                        href={item.url}
                        target="_blank"
                        rel="noopener noreferrer"
                      >
                        <span>{item.name}</span>
                        <Icon name="external-link" />
                      </a>
                      {#if item.is_non_service}
                        <span class="cat-badge">非サービス</span>
                      {/if}
                    </div>
                    {#if linked}
                      <div class="item-sub">
                        <span class="linked-badge">紐付け済み</span>
                        <span class="linked-target">{linked.serviceName}</span>
                      </div>
                    {:else if host}
                      <div class="item-sub">
                        <span class="host">{host}</span>
                      </div>
                    {/if}
                  </div>
                  <div class="item-actions">
                    {#if linked}
                      <button
                        class="btn btn-sm"
                        type="button"
                        disabled={busyKey !== undefined}
                        onclick={() => void handleUnlinkFromVaultRow(linked)}
                      >
                        解除
                      </button>
                    {:else}
                      <button
                        class="btn btn-sm"
                        type="button"
                        aria-expanded={isExpanded}
                        onclick={() => toggleVaultPicker(item)}
                      >
                        {isExpanded ? "閉じる" : "サービスへ紐付ける"}
                      </button>
                    {/if}
                  </div>
                </div>

                {#if isExpanded && !linked}
                  <div class="inline-picker">
                    <div class="field">
                      <label for={`pick-svc-${item.cipher_id}`}>
                        紐付けるサービスを検索
                      </label>
                      <input
                        id={`pick-svc-${item.cipher_id}`}
                        type="search"
                        bind:value={servicePickerQuery}
                        oninput={() =>
                          scheduleServicePickerLoad(servicePickerQuery)}
                      />
                    </div>
                    {#if loadingPickerServices}
                      <p class="picker-empty">
                        <span class="spinner" aria-hidden="true"></span>検索中…
                      </p>
                    {:else if servicePickerError}
                      <p class="error-banner" role="alert">
                        {servicePickerError}
                      </p>
                    {:else if pickerServices.length === 0}
                      <p class="picker-empty">一致するサービスがありません。</p>
                    {:else}
                      <ul class="picker-list">
                        {#each pickerServices.slice(0, 20) as svc (svc.id)}
                          <li class="picker-row">
                            <div class="picker-info">
                              <span class="picker-name">{svc.name}</span>
                              <span class="cat-badge">
                                {CATEGORY_LABELS[svc.category]}
                              </span>
                            </div>
                            <button
                              class="btn btn-sm"
                              type="button"
                              disabled={busyKey !== undefined}
                              onclick={() =>
                                void handleLinkVaultToService(item, svc)}
                            >
                              紐付ける
                            </button>
                          </li>
                        {/each}
                      </ul>
                      {#if pickerServices.length > 20}
                        <p class="picker-hint">
                          先頭 20 件を表示しています（全 {pickerServices.length}
                          件）。検索語で絞り込んでください。
                        </p>
                      {/if}
                    {/if}
                  </div>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    {/if}

    <div class="actions actions-sticky">
      {#if status.configured && status.confirmed_link_count > 0 && onopenPush}
        <button class="btn btn-primary" type="button" onclick={openPush}>
          Vaultwarden へ反映
        </button>
      {/if}
      <button class="btn" type="button" onclick={onclose}>閉じる</button>
    </div>
  {/if}
</Modal>

<style lang="sass">
  .summary-bar
    display: flex
    flex-wrap: wrap
    gap: var(--sp-1) var(--sp-3)
    margin-bottom: var(--sp-3)
    color: var(--c-muted)
    font-size: var(--fs-xs)
    font-variant-numeric: tabular-nums

  .summary-token
    white-space: nowrap

    strong
      color: var(--c-on-surface)
      font-weight: 600

  .tabs
    display: grid
    grid-template-columns: repeat(3, minmax(0, 1fr))
    gap: var(--sp-1)
    margin-bottom: var(--sp-3)

  .tab
    display: flex
    flex-direction: column
    align-items: center
    justify-content: center
    gap: 2px
    min-height: 44px
    padding: var(--sp-1) var(--sp-2)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    background: var(--c-surface)
    color: var(--c-on-surface)
    font-size: var(--fs-xs)
    font-weight: 500
    line-height: 1.3
    text-align: center
    cursor: pointer

    &:hover
      background: var(--c-hover-1)

    &[aria-selected="true"]
      border-color: var(--c-accent)
      background: var(--c-accent-subtle)

  @media (min-width: 480px)
    .tab
      font-size: var(--fs-sm)

  .tab-label
    word-break: keep-all
    overflow-wrap: break-word

  .tab-count
    color: var(--c-muted)
    font-size: var(--fs-xs)
    font-weight: 400
    font-variant-numeric: tabular-nums

  .feedback-banner
    display: flex
    flex-wrap: wrap
    align-items: center
    justify-content: space-between
    gap: var(--sp-2)
    margin: 0 0 var(--sp-3)
    padding: var(--sp-2) var(--sp-3)
    border: 1px solid var(--c-accent)
    border-radius: var(--radius-sm)
    background: var(--c-accent-subtle)
    color: var(--c-on-surface)
    font-size: var(--fs-sm)
    line-height: 1.5

  .feedback-text
    min-width: 0
    flex: 1
    overflow-wrap: anywhere

  .filter-row
    display: grid
    grid-template-columns: minmax(0, 1fr)
    gap: var(--sp-2)
    margin-bottom: var(--sp-3)

  @media (min-width: 480px)
    .filter-row
      grid-template-columns: minmax(0, 1fr) 210px

  .vault-filter-stack
    display: flex
    flex-direction: column
    gap: var(--sp-2)
    margin-bottom: var(--sp-3)

  .field
    min-width: 0

    label
      display: block
      margin-bottom: var(--sp-1)
      color: var(--c-muted)
      font-size: var(--fs-xs)
      line-height: 1.4

    input, select
      width: 100%
      min-width: 0
      height: 40px
      padding: var(--sp-1) var(--sp-2)
      border: 1px solid var(--c-border)
      border-radius: var(--radius-sm)
      background: var(--c-surface)
      color: var(--c-on-surface)
      font: inherit
      font-size: var(--fs-md)
      line-height: 1.4

      &:focus
        border-color: var(--c-accent)

    select
      cursor: pointer
      font-variant-numeric: tabular-nums

      option
        background: var(--c-surface-raised)
        color: var(--c-on-surface)

  .check-row
    display: flex
    align-items: center
    gap: var(--sp-2)
    min-height: 40px
    padding: var(--sp-1) var(--sp-2)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    background: var(--c-surface)
    font-size: var(--fs-sm)
    line-height: 1.4
    cursor: pointer

    input
      width: 18px
      height: 18px
      accent-color: var(--c-accent)
      flex-shrink: 0

  .check-label
    min-width: 0
    flex: 1
    overflow-wrap: anywhere

  .check-count
    margin-left: var(--sp-1)
    color: var(--c-muted)
    font-size: var(--fs-xs)
    font-variant-numeric: tabular-nums
    white-space: nowrap

  .notice
    margin: 0 0 var(--sp-3)
    padding: var(--sp-3)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    background: var(--c-surface)
    color: var(--c-muted)
    font-size: var(--fs-sm)
    line-height: 1.5

  .hint-text
    margin: 0 0 var(--sp-3)
    color: var(--c-muted)
    font-size: var(--fs-xs)
    line-height: 1.5

  .item-list
    list-style: none
    margin: 0 0 var(--sp-3)
    padding: 0
    display: flex
    flex-direction: column
    gap: var(--sp-2)

  .item-card
    border: 1px solid var(--c-border)
    border-radius: var(--radius-md)
    background: var(--c-surface)
    overflow: hidden

  .item-main
    display: flex
    flex-direction: column
    gap: var(--sp-2)
    padding: var(--sp-2) var(--sp-3)

  @media (min-width: 480px)
    .item-main
      flex-direction: row
      align-items: center
      justify-content: space-between

  .item-info
    display: flex
    flex-direction: column
    gap: var(--sp-1)
    min-width: 0
    flex: 1

  .item-head
    display: flex
    flex-wrap: wrap
    align-items: center
    gap: var(--sp-1) var(--sp-2)

  .item-title
    font-size: var(--fs-md)
    font-weight: 500
    line-height: 1.3
    overflow-wrap: anywhere

  .item-title-link
    font-size: var(--fs-md)
    font-weight: 500
    line-height: 1.3

  .item-sub
    display: flex
    flex-wrap: wrap
    align-items: center
    gap: var(--sp-1) var(--sp-2)
    color: var(--c-muted)
    font-size: var(--fs-xs)
    line-height: 1.4

  .sub-label
    flex-shrink: 0

  .ext-link
    display: inline-flex
    align-items: center
    gap: var(--sp-1)
    min-width: 0
    color: var(--c-link)
    text-decoration: none
    overflow-wrap: anywhere

    &:hover
      text-decoration: underline

  .host
    color: var(--c-muted)
    font-size: var(--fs-xs)
    overflow-wrap: anywhere

  .cat-badge, .status-badge, .linked-badge
    flex-shrink: 0
    padding: 1px var(--sp-2)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-full)
    color: var(--c-muted)
    font-size: var(--fs-xs)
    line-height: 1.4

  .status-badge[data-status="old"]
    border-color: var(--c-danger)
    background: var(--c-danger-subtle)
    color: var(--c-danger)

  .linked-badge
    border-color: var(--c-accent)
    background: var(--c-accent-subtle)
    color: var(--c-on-surface)

  .linked-target
    color: var(--c-on-surface)
    overflow-wrap: anywhere

  .item-actions
    display: flex
    flex-wrap: wrap
    gap: var(--sp-2)
    flex-shrink: 0

  .btn-sm
    display: inline-flex
    align-items: center
    justify-content: center
    min-height: 36px
    padding: var(--sp-1) var(--sp-3)
    font-size: var(--fs-sm)

  .inline-picker
    padding: var(--sp-3)
    border-top: 1px solid var(--c-border)
    background: var(--c-wash-raised)

  .picker-empty
    margin: var(--sp-2) 0 0
    color: var(--c-muted)
    font-size: var(--fs-xs)

  .picker-hint
    margin: var(--sp-2) 0 0
    color: var(--c-muted)
    font-size: var(--fs-xs)
    font-variant-numeric: tabular-nums

  .picker-list
    list-style: none
    margin: var(--sp-2) 0 0
    padding: 0
    display: flex
    flex-direction: column
    gap: var(--sp-1)

  .picker-row
    display: flex
    flex-direction: column
    gap: var(--sp-2)
    padding: var(--sp-2)
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    background: var(--c-surface)

  @media (min-width: 480px)
    .picker-row
      flex-direction: row
      align-items: center
      justify-content: space-between

  .picker-info
    display: flex
    flex-wrap: wrap
    align-items: center
    gap: var(--sp-1) var(--sp-2)
    min-width: 0
    flex: 1

  .picker-name
    font-size: var(--fs-sm)
    font-weight: 500
    overflow-wrap: anywhere

  .actions
    display: flex
    flex-wrap: wrap
    gap: var(--sp-2)
    margin-top: var(--sp-3)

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
</style>
