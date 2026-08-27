<script lang="ts">
  import { onMount } from "svelte";
  import { Channel, invoke } from "@tauri-apps/api/core";
  import { open } from "@tauri-apps/plugin-dialog";
  import Icon from "./Icon.svelte";
  import {
    effectiveSelectedFolders,
    hasSelectedAncestor,
    toggleFolderSelection
  } from "./folder-selection";
  import type {
    DeviceSummary,
    FolderNode,
    ImportEvent,
    ImportFailure,
    JobSnapshot,
    PlanSummary,
    ScanEvent,
    SourceFolder
  } from "./types";

  let devices: DeviceSummary[] = [];
  let selectedDeviceKey = "";
  let folders: FolderNode[] = [];
  let knownFolders = new Map<string, SourceFolder>();
  let selectedFolderIds = new Set<string>();
  let destinationRoot = "";
  let includeImages = true;
  let includeVideos = true;
  let loadingDevices = true;
  let loadingFolders = false;
  let deviceRefreshInFlight = false;
  let scanning = false;
  let importing = false;
  let statusMessage = "正在查找通过 USB 连接的手机…";
  let errorMessage = "";
  let plan: PlanSummary | null = null;
  let job: JobSnapshot | null = null;
  let failures: ImportFailure[] = [];
  let scanFolders = 0;
  let scanObjects = 0;
  let scanMedia = 0;
  let scanBytes = 0;

  $: selectedDevice = devices.find((device) => device.key === selectedDeviceKey);
  $: selectedFolders = effectiveSelectedFolders(selectedFolderIds, knownFolders);
  $: pendingFiles = plan ? Math.max(0, plan.mediaCount - plan.alreadyImportedCount) : 0;
  $: importPercent = job && job.totalBytes > 0
    ? Math.min(100, (job.completedBytes / job.totalBytes) * 100)
    : job && job.totalFiles > 0
      ? Math.min(100, (job.completedFiles / job.totalFiles) * 100)
      : 0;

  onMount(() => {
    void refreshDevices(true);
    const timer = window.setInterval(() => void refreshDevices(false), 2000);
    return () => window.clearInterval(timer);
  });

  async function refreshDevices(showLoading: boolean) {
    // WPD is deliberately single-threaded. Do not queue periodic discovery calls
    // behind a long-running scan or transfer on the same worker.
    if (deviceRefreshInFlight || scanning || importing) return;
    deviceRefreshInFlight = true;
    if (showLoading) loadingDevices = true;
    if (showLoading) errorMessage = "";
    try {
      const shouldRecoverFolders = Boolean(selectedDeviceKey) && folders.length === 0;
      const nextDevices = await invoke<DeviceSummary[]>("list_devices", {
        forceRefresh: showLoading || shouldRecoverFolders
      });
      devices = nextDevices;
      let shouldLoadFolders = false;
      if (selectedDeviceKey && !devices.some((device) => device.key === selectedDeviceKey)) {
        selectedDeviceKey = "";
        folders = [];
        knownFolders = new Map();
        selectedFolderIds = new Set();
        plan = null;
        statusMessage = "手机已断开。重新连接并选择“文件传输 / MTP”。";
      }
      if (!selectedDeviceKey && devices.length === 1) {
        selectedDeviceKey = devices[0].key;
        shouldLoadFolders = true;
      } else if (selectedDeviceKey && (showLoading || shouldRecoverFolders)) {
        shouldLoadFolders = true;
      }
      if (shouldLoadFolders) {
        await loadRootFolders(!showLoading);
      }
      if (devices.length === 0 && !scanning && !importing) {
        statusMessage = "连接手机、解锁屏幕，然后选择“文件传输 / MTP”。";
      } else if (devices.length > 0 && !selectedDeviceKey) {
        statusMessage = "请选择要备份的手机。";
      }
    } catch (error) {
      if (showLoading) {
        errorMessage = String(error);
      } else if (selectedDeviceKey && folders.length === 0) {
        statusMessage = "手机已连接，但尚未开放文件。请解锁并选择“文件传输 / MTP”。";
      }
    } finally {
      loadingDevices = false;
      deviceRefreshInFlight = false;
    }
  }

  async function chooseDevice(key: string) {
    if (scanning || importing) return;
    selectedDeviceKey = key;
    folders = [];
    knownFolders = new Map();
    selectedFolderIds = new Set();
    plan = null;
    job = null;
    failures = [];
    await loadRootFolders();
  }

  async function loadRootFolders(silent = false) {
    if (!selectedDeviceKey || loadingFolders) return;
    loadingFolders = true;
    if (!silent) errorMessage = "";
    try {
      const roots = await invoke<SourceFolder[]>("list_source_folders", {
        deviceKey: selectedDeviceKey,
        parent: null
      });
      folders = roots.map((folder) => ({ ...folder, depth: 0, expanded: false, loading: false }));
      knownFolders = new Map(roots.map((folder) => [folder.objectId, folder]));
      selectedFolderIds = new Set(
        roots.filter((folder) => folder.selectedByDefault).map((folder) => folder.objectId)
      );
      statusMessage = roots.length === 0
        ? "手机已连接，但尚未开放文件。请解锁并选择“文件传输 / MTP”，切换后会自动重试。"
        : selectedFolderIds.size > 0
          ? "已选中常见相册目录，可以开始扫描。"
          : "没有找到默认相册目录，请手动选择来源。";
    } catch (error) {
      if (silent) {
        statusMessage = "手机已连接，但尚未开放文件。请解锁并选择“文件传输 / MTP”。";
      } else {
        errorMessage = String(error);
      }
    } finally {
      loadingFolders = false;
    }
  }

  async function toggleExpanded(index: number) {
    const parent = folders[index];
    if (!parent.hasChildren || parent.loading) return;
    if (parent.expanded) {
      const parentDepth = parent.depth;
      let end = index + 1;
      while (end < folders.length && folders[end].depth > parentDepth) end += 1;
      folders = [
        ...folders.slice(0, index),
        { ...parent, expanded: false },
        ...folders.slice(end)
      ];
      return;
    }

    folders[index] = { ...parent, loading: true };
    folders = [...folders];
    try {
      const children = await invoke<SourceFolder[]>("list_source_folders", {
        deviceKey: selectedDeviceKey,
        parent
      });
      const nodes = children.map((folder) => ({
        ...folder,
        depth: parent.depth + 1,
        expanded: false,
        loading: false
      }));
      const nextKnownFolders = new Map(knownFolders);
      for (const child of children) nextKnownFolders.set(child.objectId, child);
      knownFolders = nextKnownFolders;
      folders = [
        ...folders.slice(0, index),
        { ...parent, expanded: true, loading: false },
        ...nodes,
        ...folders.slice(index + 1)
      ];
    } catch (error) {
      folders[index] = { ...parent, loading: false };
      folders = [...folders];
      errorMessage = String(error);
    }
  }

  function toggleFolder(folder: FolderNode) {
    if (scanning || importing) return;
    const nextSelection = toggleFolderSelection(folder, selectedFolderIds, knownFolders);
    selectedFolderIds = nextSelection;
    plan = null;
    statusMessage = effectiveSelectedFolders(nextSelection, knownFolders).length > 0
      ? "已选择来源，可以开始扫描。"
      : "请选择至少一个来源目录。";
  }

  function clearFolderSelection() {
    if (selectedFolders.length === 0 || scanning || importing) return;
    selectedFolderIds = new Set();
    plan = null;
    statusMessage = "请选择至少一个来源目录。";
  }

  async function chooseDestination() {
    const selected = await open({ directory: true, multiple: false, title: "选择照片备份目录" });
    if (typeof selected === "string") {
      destinationRoot = selected;
      plan = null;
    }
  }

  async function startScan() {
    if (!selectedDeviceKey || selectedFolders.length === 0 || !destinationRoot) return;
    scanning = true;
    plan = null;
    job = null;
    failures = [];
    scanFolders = 0;
    scanObjects = 0;
    scanMedia = 0;
    scanBytes = 0;
    errorMessage = "";
    statusMessage = "正在扫描手机内容…";
    const onEvent = new Channel<ScanEvent>();
    onEvent.onmessage = (message) => {
      if (message.event === "progress") {
        scanFolders = message.data.foldersScanned;
        scanObjects = message.data.objectsScanned;
        scanMedia = message.data.mediaFound;
        scanBytes = message.data.bytesFound;
      } else if (message.event === "completed") {
        plan = message.data.summary;
        scanning = false;
        statusMessage = "扫描完成，请确认导入摘要。";
      } else if (message.event === "failed" || message.event === "device_disconnected") {
        scanning = false;
        errorMessage = message.data.message;
      }
    };
    try {
      await invoke<string>("start_scan", {
        request: {
          deviceKey: selectedDeviceKey,
          selectedFolders,
          includeImages,
          includeVideos,
          destinationRoot
        },
        onEvent
      });
    } catch (error) {
      scanning = false;
      errorMessage = String(error);
    }
  }

  async function startImport() {
    if (!plan) return;
    importing = true;
    errorMessage = "";
    failures = [];
    statusMessage = "正在导入…";
    const onEvent = importChannel();
    try {
      await invoke<string>("start_import", { planId: plan.planId, onEvent });
    } catch (error) {
      importing = false;
      errorMessage = String(error);
    }
  }

  function importChannel() {
    const onEvent = new Channel<ImportEvent>();
    onEvent.onmessage = (message) => {
      if (message.event === "started" || message.event === "progress") {
        job = message.data.job;
      } else if (message.event === "file_failed") {
        failures = [...failures, message.data.failure];
      } else if (message.event === "completed") {
        job = message.data.job;
        importing = false;
        statusMessage = "本次导入已完成。";
      } else if (message.event === "paused" || message.event === "device_disconnected") {
        job = message.data.job;
        importing = false;
        statusMessage = "导入已暂停，重新连接手机后可以继续。";
      } else if (message.event === "cancelled") {
        job = message.data.job;
        importing = false;
        statusMessage = "导入已取消，已经完成的文件仍会保留。";
      } else if (message.event === "failed") {
        job = message.data.job;
        importing = false;
        errorMessage = message.data.message;
      }
    };
    return onEvent;
  }

  async function pauseImport() {
    if (!job) return;
    await invoke("pause_job", { jobId: job.jobId });
    statusMessage = "将在当前文件完成后暂停。";
  }

  async function cancelImport() {
    if (!job) return;
    await invoke("cancel_job", { jobId: job.jobId });
    statusMessage = "正在取消…";
  }

  async function resumeImport() {
    if (!job) return;
    importing = true;
    errorMessage = "";
    try {
      await invoke<string>("resume_job", { jobId: job.jobId, onEvent: importChannel() });
    } catch (error) {
      importing = false;
      errorMessage = String(error);
    }
  }

  async function retryFailures() {
    if (!job) return;
    importing = true;
    failures = [];
    try {
      await invoke<string>("retry_failures", { jobId: job.jobId, onEvent: importChannel() });
    } catch (error) {
      importing = false;
      errorMessage = String(error);
    }
  }

  function formatBytes(value: number) {
    if (!Number.isFinite(value) || value <= 0) return "0 B";
    const units = ["B", "KB", "MB", "GB", "TB"];
    const unit = Math.min(units.length - 1, Math.floor(Math.log(value) / Math.log(1024)));
    return `${(value / 1024 ** unit).toFixed(unit > 1 ? 1 : 0)} ${units[unit]}`;
  }

  function formatEta(seconds?: number) {
    if (seconds === undefined) return "估算中";
    if (seconds < 60) return `约 ${seconds} 秒`;
    const minutes = Math.ceil(seconds / 60);
    return `约 ${minutes} 分钟`;
  }
</script>

<svelte:head>
  <meta name="description" content="通过 Windows MTP 备份 Android 手机照片" />
</svelte:head>

<main class="shell">
  <nav class="topbar" aria-label="应用导航">
    <div class="topbar-inner">
      <strong>MTPic</strong>
      <span>手机照片备份</span>
    </div>
  </nav>

  {#if errorMessage}
    <section class="notice error" role="alert">
      <strong>操作失败</strong>
      <span>{errorMessage}</span>
      <button aria-label="关闭错误" on:click={() => (errorMessage = "")}>×</button>
    </section>
  {/if}

  <section class="workspace">
    <header class="page-intro">
      <h1>备份照片与视频</h1>
      <p>连接手机，选择内容和保存位置。</p>
    </header>

    <article class="card device-card">
      <div class="card-heading">
        <h2>手机</h2>
        <button class="text-button" disabled={loadingDevices || importing || scanning} on:click={() => refreshDevices(true)}>
          {loadingDevices ? "正在刷新" : "重新检测"}
        </button>
      </div>

      {#if devices.length === 0}
        <div class="empty-state">
          <div class="state-icon"><Icon name="cable" size={26} /></div>
          <div>
            <strong>未检测到手机</strong>
            <p>解锁手机，并在 USB 选项中选择“文件传输”。</p>
          </div>
        </div>
      {:else}
        <div class="device-list">
          {#each devices as device}
            <button
              class:selected={device.key === selectedDeviceKey}
              class="device-option"
              disabled={importing || scanning}
              on:click={() => chooseDevice(device.key)}
            >
              <span class="option-icon"><Icon name="phone" size={24} /></span>
              <span>
                <strong>{device.friendlyName}</strong>
                <small>{[device.manufacturer, device.model].filter(Boolean).join(" · ") || "Android MTP 设备"}</small>
              </span>
              {#if device.key === selectedDeviceKey}
                <span class="selected-check"><Icon name="check" size={17} strokeWidth={2.2} /></span>
              {:else}
                <em>选择</em>
              {/if}
            </button>
          {/each}
        </div>
      {/if}
    </article>

    <div class="two-column">
      <article class="card">
        <div class="card-heading compact">
          <h2>来源</h2>
          <div class="source-heading-actions">
            <span class="count-badge">已选 {selectedFolders.length} 个</span>
            <button
              class="text-button clear-folders-button"
              disabled={selectedFolders.length === 0 || scanning || importing}
              on:click={clearFolderSelection}
            >全部取消</button>
          </div>
        </div>
        {#if loadingFolders}
          <div class="skeleton-list"><i></i><i></i><i></i></div>
        {:else if folders.length === 0}
          <p class="muted-block">
            {selectedDeviceKey
              ? "请解锁手机并选择“文件传输 / MTP”，切换后会自动重试。"
              : "选择手机后，这里会显示 DCIM、Pictures、Movies 等目录。"}
          </p>
        {:else}
          <div class="folder-list">
            {#each folders as folder, index (folder.objectId)}
              {@const includedByParent = hasSelectedAncestor(folder, selectedFolderIds, knownFolders)}
              <div
                class="folder-row"
                class:included-by-parent={includedByParent}
                style={`--depth:${folder.depth}`}
              >
                <button
                  class="expand-button"
                  disabled={!folder.hasChildren || scanning || importing}
                  aria-label={folder.expanded ? "收起目录" : "展开目录"}
                  on:click={() => toggleExpanded(index)}
                >
                  {#if folder.loading}
                    <span class="mini-spinner"></span>
                  {:else}
                    <Icon name={folder.expanded ? "chevron-down" : "chevron-right"} size={16} />
                  {/if}
                </button>
                <label
                  aria-disabled={includedByParent}
                  title={includedByParent ? "已随父目录包含" : undefined}
                >
                  <input
                    type="checkbox"
                    checked={selectedFolderIds.has(folder.objectId)}
                    disabled={includedByParent || scanning || importing}
                    on:change={() => toggleFolder(folder)}
                  />
                  <span class="custom-check"><Icon name="check" size={13} strokeWidth={2.2} /></span>
                  <span class="folder-icon"><Icon name="folder" size={22} /></span>
                  <span>
                    <strong>{folder.displayName}</strong>
                    <small>{folder.storageName}{folder.relativePath ? ` · ${folder.relativePath}` : ""}{includedByParent ? " · 已随父目录包含" : ""}</small>
                  </span>
                </label>
              </div>
            {/each}
          </div>
        {/if}
        <div class="media-toggles">
          <label><input type="checkbox" bind:checked={includeImages} /> 照片</label>
          <label><input type="checkbox" bind:checked={includeVideos} /> 视频</label>
        </div>
      </article>

      <article class="card destination-card">
        <div class="card-heading compact">
          <h2>保存到</h2>
        </div>
        <button class="destination-picker" on:click={chooseDestination} disabled={importing || scanning}>
          <span class="option-icon"><Icon name="drive" size={24} /></span>
          <span>
            <small>{destinationRoot ? "保存位置" : "尚未选择"}</small>
            <strong>{destinationRoot || "选择电脑上的文件夹"}</strong>
          </span>
          <em>选择</em>
        </button>
        <div class="path-preview">
          <span>目录结构</span>
          <code>{destinationRoot || "备份目录"}\{selectedDevice?.friendlyName || "手机名称"}\内部存储\DCIM\…</code>
        </div>
        <p class="safety-note"><span><Icon name="check" size={15} strokeWidth={2.2} /></span> 只读取手机，不覆盖已有文件。</p>
      </article>
    </div>

    {#if scanning}
      <article class="card operation-card">
        <div class="scan-animation"><span></span></div>
        <div class="grow">
          <h2>正在扫描</h2>
          <p>已扫描 {scanFolders.toLocaleString()} 个目录，检查 {scanObjects.toLocaleString()} 个对象，发现 {scanMedia.toLocaleString()} 个媒体文件 · 已统计 {formatBytes(scanBytes)}</p>
          <div class="indeterminate"><i></i></div>
        </div>
      </article>
    {:else if plan && !job}
      <article class="card review-card">
        <div class="review-stats">
          <div><strong>{plan.mediaCount.toLocaleString()}</strong><span>文件</span></div>
          <div><strong>{formatBytes(plan.totalBytes)}</strong><span>总容量</span></div>
          <div><strong>{plan.alreadyImportedCount.toLocaleString()}</strong><span>此位置已备份</span></div>
          <div><strong>{pendingFiles.toLocaleString()}</strong><span>待导入</span></div>
        </div>
        {#if plan.collisionCount > 0 || plan.unknownSizeCount > 0}
          <p class="review-note">{plan.collisionCount} 个同名文件将自动重命名；{plan.unknownSizeCount} 个文件未报告大小。</p>
        {/if}
        <button class="primary-button" disabled={pendingFiles === 0} on:click={startImport}>
          {pendingFiles === 0 ? "所有文件都已备份" : `开始导入 ${pendingFiles.toLocaleString()} 个文件`}
        </button>
      </article>
    {:else if job}
      <article class="card progress-card">
        <div class="progress-heading">
          <div>
            <p class="step-label">{job.state === "completed" ? "导入完成" : job.state === "paused" ? "导入已暂停" : "正在导入"}</p>
            <h2>{job.currentFile || statusMessage}</h2>
          </div>
          <strong>{importPercent.toFixed(1)}%</strong>
        </div>
        <div class="progress-track"><i style={`width:${importPercent}%`}></i></div>
        <div class="progress-meta">
          <span>{job.completedFiles.toLocaleString()} / {job.totalFiles.toLocaleString()} 个文件</span>
          <span>{formatBytes(job.completedBytes)} / {formatBytes(job.totalBytes)}</span>
          <span>{formatBytes(job.bytesPerSecond)}/s</span>
          <span>{formatEta(job.etaSeconds)}</span>
        </div>
        <div class="progress-actions">
          {#if importing}
            <button class="secondary-button" on:click={pauseImport}>暂停</button>
            <button class="danger-button" on:click={cancelImport}>取消</button>
          {:else if job.state === "paused"}
            <button class="primary-button small" on:click={resumeImport}>继续导入</button>
          {/if}
          {#if !importing && job.failedFiles > 0}
            <button class="secondary-button" on:click={retryFailures}>重试失败文件</button>
          {/if}
        </div>
      </article>
    {:else}
      <div class="scan-action">
        <button
          class="primary-button"
          disabled={!selectedDeviceKey || selectedFolders.length === 0 || !destinationRoot || (!includeImages && !includeVideos)}
          on:click={startScan}
        >扫描照片和视频</button>
        <p>{statusMessage}</p>
      </div>
    {/if}

    {#if failures.length > 0}
      <article class="card failure-card">
        <h2>{failures.length} 个文件暂未导入</h2>
        <p>连接稳定后可以重试。</p>
        <div class="failure-list">
          {#each failures as failure}
            <div><strong>{failure.sourcePath}</strong><span>{failure.errorCode || failure.operation} · {failure.message}</span></div>
          {/each}
        </div>
      </article>
    {/if}
  </section>

  <footer>
    <span>MTPic 0.1.2 · 本地备份</span>
  </footer>
</main>
