<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { open } from '@tauri-apps/plugin-dialog';
  import { openPath, openUrl, revealItemInDir } from '@tauri-apps/plugin-opener';
  import { getCurrentWindow } from '@tauri-apps/api/window';
  import {
    ArchiveFileIcon,
    BalloonHelp,
    Button,
    Checkbox,
    DataTable,
    DownloadIcon,
    Dropdown,
    EditIcon,
    ErrorBanner,
    ModalDialog,
    Notification,
    PdfFileIcon,
    ProgressBar,
    TextInput,
    TrashIcon,
    TitleBar,
    getSystem7WindowStyle
  } from '@lkmc/system7-ui';

  import type {
    ApiKeyStatus,
    ConversionJob,
    ConvertProgressEvent,
    ConvertRequest,
    ConvertResponse,
    InputEstimate,
    JobMetadata,
    SystemColors
  } from '#lib/types.ts';
  import { TauriService } from '#lib/tauri.ts';
  import { notifications } from '#lib/util/notifications.ts';
  import { WindowManager } from '#lib/windowManager.ts';
  import UpdateNotice from '#lib/components/UpdateNotice.svelte';
  import JobDetailsDialog from '#lib/components/JobDetailsDialog.svelte';

  type SortColumn = 'file' | 'status' | 'output' | 'detail';

  const tableColumns = [
    { key: 'file', label: 'File', width: '30%', sortable: true },
    { key: 'status', label: 'Status', width: '11%', sortable: true },
    { key: 'output', label: 'Output', width: '26%', sortable: true },
    { key: 'detail', label: 'Details', width: '23%', sortable: true },
    { key: 'remove', label: '', width: '10%', align: 'right' as const, sortable: false }
  ];

  const MISTRAL_API_KEYS_URL = 'https://console.mistral.ai/home?profile_dialog=api-keys';
  const SETTINGS_STORAGE_KEY = 'baegun.desktop.settings.v1';

  type PersistedSettings = {
    outputDir: string;
    includeImages: boolean;
    comicMode: boolean;
    validate: boolean;
    cacheOcr: boolean;
    language: string;
  };

  type SettingsDraft = {
    includeImages: boolean;
    comicMode: boolean;
    validate: boolean;
    cacheOcr: boolean;
    language: string;
  };

  const EMPTY_SETTINGS_DRAFT: SettingsDraft = {
    includeImages: true,
    comicMode: false,
    validate: false,
    cacheOcr: true,
    language: ''
  };

  type LegacyPersistedSettings = Partial<PersistedSettings> & {
    apiKey?: unknown;
  };

  const LANGUAGE_OPTIONS = [
    { value: '', label: 'Auto-detect' },
    { value: 'en', label: 'English' },
    { value: 'de', label: 'Deutsch' },
    { value: 'fr', label: 'Français' },
    { value: 'es', label: 'Español' },
    { value: 'it', label: 'Italiano' },
    { value: 'pt', label: 'Português' },
    { value: 'nl', label: 'Nederlands' },
    { value: 'sv', label: 'Svenska' },
    { value: 'pl', label: 'Polski' },
    { value: 'ja', label: '日本語' },
    { value: 'zh', label: '中文' },
    { value: 'ko', label: '한국어' },
    { value: 'ar', label: 'العربية' },
    { value: 'ru', label: 'Русский' },
    { value: 'tr', label: 'Türkçe' }
  ];

  const STAGE_LABELS: Record<ConvertProgressEvent['stage'], string> = {
    reading_input: 'Input',
    ocr: 'OCR',
    normalize: 'Normalize',
    package_epub: 'Package',
    validate: 'Validate',
    complete: 'Complete'
  };

  let jobs: ConversionJob[] = [];
  let apiKeyInput = '';
  let apiKeyStatus: ApiKeyStatus = { stored: false, environment: false, configured: false };
  let apiKeyBusy = false;
  let outputDir = '';
  let includeImages = true;
  let comicMode = false;
  let validate = false;
  let cacheOcr = true;
  let language = '';
  let settingsDraft: SettingsDraft = { ...EMPTY_SETTINGS_DRAFT };

  let converting = false;
  let systemColors: SystemColors | null = null;
  let showProgressModal = false;
  let progressCurrent = 0;
  let progressTotal = 1;
  let stageStep = 0;
  let stageTotal = 0;
  let statusMessage = 'Idle';
  let errorMessage = '';
  let windowFocused = true;
  let isWindowShaded = false;
  let isDropActive = false;
  let showSettingsDialog = false;
  let showMetadataDialog = false;
  let editingMetadataJobId: string | null = null;
  let editingTitle = '';
  let editingAuthor = '';
  let editingPublisher = '';
  let metadataError = '';
  let savingMetadata = false;
  let outputDirDropArmed = false;
  let outputDropElement: HTMLElement | null = null;
  let windowScaleFactor = 1;
  let activeJobPath: string | null = null;
  let lastFinishedOutputPath = '';
  let cancelRequested = false;
  let settingsLoaded = false;
  let backgroundAnnouncement = '';
  let selectedJobId: string | null = null;
  let sortColumn: SortColumn = 'file';
  let sortDirection: 'asc' | 'desc' = 'asc';
  let inputEstimates: Record<string, InputEstimate> = {};
  let estimateRequestId = 0;

  const appWindow = getCurrentWindow();
  const windowManager = new WindowManager();

  $: pendingCount = jobs.filter((job) => job.status === 'pending').length;
  $: doneCount = jobs.filter((job) => job.status === 'done').length;
  $: failedCount = jobs.filter((job) => job.status === 'error').length;
  $: finishedCount = jobs.filter((job) => job.status === 'done' || job.status === 'error').length;
  $: selectedJob = selectedJobId ? (jobs.find((job) => job.id === selectedJobId) ?? null) : null;
  $: sortedJobs = [...jobs].sort((left, right) => compareJobs(left, right, sortColumn, sortDirection));
  $: pendingPdfPaths = jobs
    .filter((job) => job.status === 'pending' && isPdf(job.path))
    .map((job) => job.path);
  $: estimateSummary = buildEstimateSummary(pendingPdfPaths, inputEstimates);
  $: missingApiKey = !apiKeyStatus.configured;
  $: pendingPdfCount = jobs.filter((job) => job.status === 'pending' && isPdf(job.path)).length;
  $: blockedPdfCount = missingApiKey ? pendingPdfCount : 0;
  $: convertiblePendingCount = pendingCount - blockedPdfCount;
  $: convertDisabled = converting || savingMetadata || convertiblePendingCount === 0;
  $: convertButtonLabel = blockedPdfCount > 0 && convertiblePendingCount > 0 ? 'Convert CBZ Only' : 'Convert All';
  $: openTargetDisabled = doneCount === 0;
  $: convertDisabledMessage = [
    blockedPdfCount > 0 && convertiblePendingCount === 0 ? 'Set the Mistral API key in Settings for pending PDFs.' : '',
    pendingCount === 0 ? 'Add at least one book first.' : ''
  ]
    .filter(Boolean)
    .join('\n');
  $: convertButtonHelp = convertDisabled
    ? convertDisabledMessage
    : blockedPdfCount > 0
      ? `${blockedPdfCount} ${blockedPdfCount === 1 ? 'PDF needs' : 'PDFs need'} a Mistral API key and will stay pending.`
      : '';
  $: convertBlockedHint = pendingCount > 0 ? convertButtonHelp : '';
  $: openTargetDisabledMessage = doneCount === 0 ? 'Convert at least one book first.' : '';

  $: if (settingsLoaded) {
    persistSettings({
      outputDir,
      includeImages,
      comicMode,
      validate,
      cacheOcr,
      language
    });
  }

  $: windowStyle = systemColors ? getSystem7WindowStyle(systemColors) : '';
  $: documentTitle = converting
    ? `Baegun — ${progressCurrent} of ${progressTotal}`
    : backgroundAnnouncement
      ? `Baegun — ${backgroundAnnouncement}`
      : 'Baegun';

  function notify(message: string, type: 'info' | 'success' | 'error' = 'info') {
    // A result that lands while the window is in the background stays in the
    // notice dock until the user has had a chance to see it.
    notifications.add(message, type, windowFocused ? 5000 : 0);
  }

  function plural(count: number, singular: string): string {
    return `${count} ${count === 1 ? singular : `${singular}s`}`;
  }

  function handleConvertProgress(progress: ConvertProgressEvent) {
    if (!converting || !activeJobPath) {
      return;
    }

    if (progress.input_path !== activeJobPath) {
      return;
    }

    const stageLabel = STAGE_LABELS[progress.stage] ?? 'Progress';
    stageStep = progress.step;
    stageTotal = progress.total_steps;
    const cancelSuffix = cancelRequested ? ' (stopping)' : '';
    statusMessage = `${basename(progress.input_path)} · ${stageLabel}: ${progress.message}${cancelSuffix}`;
  }

  function loadPersistedSettings(): string | null {
    let raw: string | null = null;
    try {
      raw = localStorage.getItem(SETTINGS_STORAGE_KEY);
    } catch {
      return null;
    }
    if (!raw) {
      return null;
    }

    try {
      const parsed = JSON.parse(raw) as LegacyPersistedSettings;

      if (typeof parsed.outputDir === 'string') {
        outputDir = parsed.outputDir;
      }

      if (typeof parsed.includeImages === 'boolean') {
        includeImages = parsed.includeImages;
      }

      if (typeof parsed.comicMode === 'boolean') {
        comicMode = parsed.comicMode;
      }

      if (typeof parsed.validate === 'boolean') {
        validate = parsed.validate;
      }

      if (typeof parsed.cacheOcr === 'boolean') {
        cacheOcr = parsed.cacheOcr;
      }

      if (
        typeof parsed.language === 'string' &&
        LANGUAGE_OPTIONS.some((option) => option.value === parsed.language)
      ) {
        language = parsed.language;
      }

      if (typeof parsed.apiKey === 'string' && parsed.apiKey.trim().length > 0) {
        return parsed.apiKey.trim();
      }
    } catch {
      try {
        localStorage.removeItem(SETTINGS_STORAGE_KEY);
      } catch {
        // Storage is unavailable; keep the defaults for this session.
      }
    }
    return null;
  }

  async function initializeSettings(legacyApiKey: string | null) {
    if (legacyApiKey) {
      try {
        apiKeyStatus = await TauriService.storeApiKey(legacyApiKey);
        notifications.add('Moved the saved API key out of the window storage.', 'info');
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        notifications.add(`Could not move the saved API key into private storage: ${message}`, 'error');
        return;
      }
    }

    await refreshApiKeyStatus();
    settingsLoaded = true;
  }

  async function refreshApiKeyStatus() {
    try {
      apiKeyStatus = await TauriService.apiKeyStatus();
    } catch {
      // Keep the previous status; conversion will report a missing key if needed.
    }
  }

  function persistSettings(settings: PersistedSettings) {
    try {
      localStorage.setItem(SETTINGS_STORAGE_KEY, JSON.stringify(settings));
    } catch {
      // Keep changes for this session when storage is unavailable or full.
    }
  }

  onMount(() => {
    const legacyApiKey = loadPersistedSettings();
    void initializeSettings(legacyApiKey);
    void loadSystemColors();
    void loadWindowScaleFactor();

    const unlistenFocus = appWindow.onFocusChanged(({ payload }) => {
      windowFocused = payload;
      if (payload && backgroundAnnouncement) {
        backgroundAnnouncement = '';
      }
    });

    const unlistenProgress = TauriService.listenConvertProgress((progress) => {
      handleConvertProgress(progress);
    });

    const unlistenDrop = appWindow.onDragDropEvent((event: any) => {
      const payload = event?.payload;
      const eventType = payload?.type;

      if (eventType === 'enter' || eventType === 'over') {
        const overOutputFolder = isDropOverOutputTarget(payload?.position);
        outputDirDropArmed = overOutputFolder;
        isDropActive = !overOutputFolder;
        return;
      }

      if (eventType === 'leave') {
        isDropActive = false;
        outputDirDropArmed = false;
        return;
      }

      if (eventType === 'drop') {
        const droppedPaths = (payload.paths as string[]) ?? [];
        const droppedOnOutputDirectory = outputDirDropArmed;

        isDropActive = false;
        outputDirDropArmed = false;

        if (droppedOnOutputDirectory) {
          void setOutputDirectoryFromDrop(droppedPaths);
          return;
        }

        void addDroppedPaths(droppedPaths);
      }
    });

    return () => {
      unlistenFocus.then((fn) => fn());
      unlistenDrop.then((fn) => fn());
      unlistenProgress.then((fn) => fn());
    };
  });

  async function loadSystemColors() {
    try {
      systemColors = await TauriService.getSystemColors();
    } catch {
      systemColors = null;
    }
  }

  async function loadWindowScaleFactor() {
    try {
      windowScaleFactor = await appWindow.scaleFactor();
    } catch {
      windowScaleFactor = 1;
    }
  }

  function isDropOverOutputTarget(position: { x: number; y: number } | undefined): boolean {
    if (!position || !outputDropElement) {
      return false;
    }

    const scale = windowScaleFactor || 1;
    const x = position.x / scale;
    const y = position.y / scale;
    const rect = outputDropElement.getBoundingClientRect();
    return x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom;
  }

  async function chooseBookFiles() {
    try {
      const selected = await open({
        multiple: true,
        filters: [{ name: 'Books', extensions: ['pdf', 'cbz'] }]
      });
      addPathsAndNotify(normalizeSelection(selected));
    } catch {
      notifications.add('Unable to open the file chooser.', 'error');
    }
  }

  async function chooseOutputDirectory() {
    const selected = await open({
      directory: true,
      multiple: false
    });
    const path = normalizeSelection(selected)[0];
    if (path) {
      outputDir = path;
    }
  }

  function normalizeSelection(selected: string | string[] | null): string[] {
    if (!selected) {
      return [];
    }
    return Array.isArray(selected) ? selected : [selected];
  }

  async function openSettingsDialog() {
    settingsDraft = { includeImages, comicMode, validate, cacheOcr, language };
    showSettingsDialog = true;
    void refreshApiKeyStatus();
    await tick();
    document.querySelector('.s7-fixed-dialog[role="dialog"]')?.setAttribute('aria-label', 'Settings');
  }

  async function saveApiKey() {
    const key = apiKeyInput.trim();
    if (!key || apiKeyBusy) {
      return;
    }

    apiKeyBusy = true;
    try {
      apiKeyStatus = await TauriService.storeApiKey(key);
      apiKeyInput = '';
      notifications.add('API key saved outside the window storage.', 'success');
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      notifications.add(message, 'error');
    } finally {
      apiKeyBusy = false;
    }
  }

  async function removeSavedApiKey() {
    if (apiKeyBusy) {
      return;
    }

    apiKeyBusy = true;
    try {
      apiKeyStatus = await TauriService.clearApiKey();
      notifications.add('Saved API key removed.', 'info');
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      notifications.add(message, 'error');
    } finally {
      apiKeyBusy = false;
    }
  }

  function saveSettingsDialog() {
    includeImages = settingsDraft.includeImages;
    comicMode = settingsDraft.comicMode;
    validate = settingsDraft.validate;
    cacheOcr = settingsDraft.cacheOcr;
    language = settingsDraft.language;
    showSettingsDialog = false;
  }

  function closeSettingsDialog() {
    showSettingsDialog = false;
  }

  async function openMistralApiKeysPage() {
    try {
      await openUrl(MISTRAL_API_KEYS_URL);
    } catch (error) {
      notify(errorText(error, 'Unable to open the Mistral API keys page.'), 'error');
    }
  }

  async function openTargetFolder() {
    if (doneCount === 0) {
      return;
    }

    const target = outputDir.trim().length > 0 ? outputDir.trim() : dirname(lastFinishedOutputPath);
    if (!target) {
      return;
    }

    try {
      await TauriService.openOutputFolder(target);
    } catch (error) {
      notify(errorText(error, 'Unable to open the target folder.'), 'error');
    }
  }

  async function setOutputDirectoryFromDrop(paths: string[]) {
    for (const path of paths) {
      try {
        const isDirectory = await TauriService.isDirectory(path);
        if (!isDirectory) {
          continue;
        }

        outputDir = path;
        notify('Output folder set from dropped folder.', 'info');
        return;
      } catch {
        continue;
      }
    }

    addPathsAndNotify(paths);
  }

  async function addDroppedPaths(paths: string[]) {
    const directFiles: string[] = [];
    const folders: string[] = [];

    for (const path of paths) {
      let directory = false;
      try {
        directory = await TauriService.isDirectory(path);
      } catch {
        directory = false;
      }
      if (directory) {
        folders.push(path);
      } else {
        directFiles.push(path);
      }
    }

    const expanded = [...directFiles];
    let foundInFolders = 0;
    let folderError = false;

    for (const folder of folders) {
      try {
        const books = await TauriService.listBooks(folder);
        foundInFolders += books.length;
        expanded.push(...books);
      } catch (error) {
        folderError = true;
        const message = error instanceof Error ? error.message : String(error);
        notify(message, 'error');
      }
    }

    const added = addPathsAndNotify(expanded);
    if (folders.length > 0 && foundInFolders === 0 && added === 0 && !folderError) {
      notifications.add('No PDF or CBZ books found in that folder.', 'info');
    }
  }

  function addPaths(paths: string[]): number {
    const existing = new Set(jobs.map((job) => job.path));
    let added = 0;

    for (const path of paths) {
      if (!/\.(pdf|cbz)$/i.test(path)) {
        continue;
      }
      if (existing.has(path)) {
        continue;
      }

      jobs = [
        ...jobs,
        {
          id: path,
          path,
          status: 'pending'
        }
      ];
      existing.add(path);
      added += 1;
    }

    return added;
  }

  function addPathsAndNotify(paths: string[]): number {
    const added = addPaths(paths);
    if (added > 0) {
      notify(`Added ${plural(added, 'book')} to queue.`, 'info');
      void refreshInputEstimates();
    }
    return added;
  }

  async function refreshInputEstimates() {
    const paths = jobs
      .filter((job) => job.status === 'pending' && isPdf(job.path))
      .map((job) => job.path);
    const requestId = ++estimateRequestId;
    if (paths.length === 0) {
      inputEstimates = {};
      return;
    }

    try {
      const results = await TauriService.estimateInputs(paths);
      if (requestId !== estimateRequestId) {
        return;
      }
      const next: Record<string, InputEstimate> = {};
      for (const estimate of results) {
        next[estimate.path] = estimate;
      }
      inputEstimates = next;
    } catch {
      if (requestId === estimateRequestId) {
        inputEstimates = {};
      }
    }
  }

  function buildEstimateSummary(
    paths: string[],
    estimates: Record<string, InputEstimate>
  ): string {
    if (paths.length === 0) {
      return '';
    }
    const loaded = paths.map((path) => estimates[path]);
    if (loaded.some((estimate) => !estimate)) {
      return '';
    }

    const known = loaded.filter(
      (estimate): estimate is InputEstimate => estimate !== undefined && estimate.pages !== null
    );
    const unknown = loaded.length - known.length;
    const totalPages = known.reduce((sum, estimate) => sum + (estimate.pages ?? 0), 0);
    const totalCost = known.reduce((sum, estimate) => sum + (estimate.estimated_cost_usd ?? 0), 0);
    const label = `${paths.length} PDF${paths.length === 1 ? '' : 's'}`;
    if (unknown === 0) {
      return `${label}, about ${totalPages} pages, about $${totalCost.toFixed(2)}`;
    }
    const knownPart =
      known.length > 0
        ? `, ${known.length} with about ${totalPages} pages / $${totalCost.toFixed(2)} estimated`
        : '';
    return `${label}, ${unknown} page count${unknown === 1 ? '' : 's'} unavailable${knownPart}`;
  }

  function dirname(path: string): string {
    const trimmed = path.replace(/[\\/]+$/, '');
    const index = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'));
    if (index < 0) {
      return '.';
    }
    if (index === 0) {
      return trimmed[0];
    }
    if (index === 2 && /^[A-Za-z]:[\\/]/.test(trimmed)) {
      return trimmed.slice(0, 3);
    }
    return trimmed.slice(0, index);
  }

  function removeJob(id: string) {
    if (converting || savingMetadata) {
      return;
    }

    jobs = jobs.filter((job) => job.id !== id);
    void refreshInputEstimates();
  }

  function clearFinished() {
    jobs = jobs.filter((job) => job.status === 'pending' || job.status === 'running');
    void refreshInputEstimates();
  }

  function retryJob(id: string) {
    if (converting) {
      return;
    }

    jobs = jobs.map((job) =>
      job.id === id && job.status === 'error'
        ? { ...job, status: 'pending', message: undefined, outputPath: undefined, result: undefined }
        : job
    );
    selectedJobId = null;
  }

  function retryFailed() {
    if (converting) {
      return;
    }

    jobs = jobs.map((job) =>
      job.status === 'error'
        ? { ...job, status: 'pending', message: undefined, outputPath: undefined, result: undefined }
        : job
    );
    selectedJobId = null;
  }

  function openJobDetails(id: string) {
    selectedJobId = id;
  }

  function closeJobDetails() {
    selectedJobId = null;
  }

  async function openJobBook(path: string) {
    try {
      await openPath(path);
    } catch (error) {
      notify(errorText(error, 'Unable to open the book.'), 'error');
    }
  }

  async function revealJobBook(path: string) {
    try {
      await revealItemInDir(path);
    } catch (error) {
      notify(errorText(error, 'Unable to show the book in its folder.'), 'error');
    }
  }

  function errorText(error: unknown, fallback: string): string {
    if (typeof error === 'string' && error.trim().length > 0) {
      return error;
    }
    if (error instanceof Error && error.message.trim().length > 0) {
      return error.message;
    }
    return fallback;
  }

  function formatResult(result: ConvertResponse): string {
    const parts = [plural(result.pages_processed, 'page'), plural(result.chapters, 'chapter')];
    if (result.cache_hit) {
      parts.push('from cache');
    }
    if (result.validation_warnings > 0) {
      parts.push(plural(result.validation_warnings, 'warning'));
    }
    return parts.join(' · ');
  }

  function isCbz(path: string): boolean {
    return /\.cbz$/i.test(path);
  }

  function handleComicModeChange(checked: boolean) {
    settingsDraft = {
      ...settingsDraft,
      comicMode: checked,
      includeImages: checked ? true : settingsDraft.includeImages
    };
  }

  function requestCancelConversion() {
    if (!converting || cancelRequested) {
      return;
    }

    cancelRequested = true;
    void TauriService.cancelConversion();
    if (activeJobPath) {
      statusMessage = `Stopping ${basename(activeJobPath)}...`;
    } else {
      statusMessage = 'Stopping...';
    }
  }

  async function convertAll() {
    if (converting) {
      return;
    }

    const pending = jobs.filter((job) => job.status === 'pending');
    const runnable = missingApiKey ? pending.filter((job) => !isPdf(job.path)) : pending;
    if (runnable.length === 0) {
      if (pending.length === 0) {
        notify('Queue is empty.', 'info');
      } else {
        errorMessage = 'Missing API key. Pending PDFs require a Mistral API key; CBZ files do not.';
      }
      return;
    }
    const blockedPdfCountAtStart = pending.length - runnable.length;
    const runJobIds = new Set(runnable.map((job) => job.id));

    converting = true;
    cancelRequested = false;
    backgroundAnnouncement = '';
    showProgressModal = true;
    errorMessage = '';
    progressCurrent = 0;
    progressTotal = runnable.length;
    stageStep = 0;
    stageTotal = 0;
    statusMessage = `Converting ${runnable.length} file(s)...`;

    // Seed with outputs already produced in this queue so a re-run cannot
    // silently overwrite them with a same-named book from another folder.
    const usedOutputs = new Set(
      jobs
        .filter((job) => job.outputPath)
        .map((job) => (job.outputPath as string).toLowerCase())
    );

    for (const job of runnable) {
      if (cancelRequested) {
        break;
      }

      activeJobPath = job.path;
      updateJob(job.id, { status: 'running', message: undefined });
      statusMessage = `Converting ${basename(job.path)}...`;

      const outputRoot = outputDir.trim().length > 0 ? outputDir.trim() : dirname(job.path);
      const outputPath = deriveOutputPath(outputRoot, job.path, usedOutputs);
      usedOutputs.add(outputPath.toLowerCase());

      const request: ConvertRequest = {
        input_path: job.path,
        output_path: outputPath,
        language: language || undefined,
        include_images: isPdf(job.path) ? includeImages || comicMode : true,
        comic_mode: isPdf(job.path) && comicMode,
        no_cache: !cacheOcr,
        validate,
        quiet: true,
        verbose: false
      };

      try {
        const result = await TauriService.convertBook(request);
        lastFinishedOutputPath = result.output_path;
        updateJob(job.id, {
          status: 'done',
          outputPath: result.output_path,
          result,
          metadata: metadataFromResponse(result),
          request,
          message: formatResult(result)
        });
        if (result.warnings.length > 0) {
          notify(result.warnings.join(' '), 'info');
        }
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        if (cancelRequested && message.toLowerCase().includes('cancel')) {
          updateJob(job.id, {
            status: 'pending',
            message: 'Stopped before completion.',
            outputPath: undefined
          });
        } else {
          updateJob(job.id, {
            status: 'error',
            message
          });
        }
      }

      progressCurrent += 1;
      stageStep = 0;
      stageTotal = 0;
      activeJobPath = null;
    }

    const runJobs = jobs.filter((job) => runJobIds.has(job.id));
    const pendingRemaining =
      runJobs.filter((job) => job.status === 'pending').length + blockedPdfCountAtStart;
    const failures = runJobs.filter((job) => job.status === 'error').length;
    const successes = runJobs.filter((job) => job.status === 'done').length;
    const canceled = cancelRequested && pendingRemaining > 0;

    if (canceled) {
      if (failures > 0) {
        errorMessage = `${plural(failures, 'book')} failed to convert before stopping.`;
        notify(
          `Stopped with ${plural(successes, 'book')} converted, ${failures} failed, ${pendingRemaining} still queued.`,
          'error'
        );
      } else {
        notify(`Stopped after ${plural(successes, 'book')}; ${pendingRemaining} still queued.`, 'info');
      }
    } else if (failures > 0) {
      errorMessage = `${plural(failures, 'book')} failed to convert.`;
      notify(`${plural(successes, 'book')} converted, ${failures} failed.`, 'error');
    } else if (blockedPdfCountAtStart > 0) {
      const cbzDescription = `${successes} CBZ ${successes === 1 ? 'file' : 'files'}`;
      const pdfDescription = `${blockedPdfCountAtStart} ${blockedPdfCountAtStart === 1 ? 'PDF needs' : 'PDFs need'}`;
      notify(
        `Converted ${cbzDescription}. ${pdfDescription} a Mistral API key and ${blockedPdfCountAtStart === 1 ? 'remains' : 'remain'} pending.`,
        'success'
      );
    } else {
      notify(`Converted ${plural(successes, 'book')}.`, 'success');
    }

    if (!windowFocused) {
      backgroundAnnouncement =
        failures > 0
          ? `${plural(successes, 'book')} converted, ${failures} failed`
          : `${plural(successes, 'book')} ready`;
    }

    activeJobPath = null;
    stageStep = 0;
    stageTotal = 0;
    statusMessage = 'Idle';
    converting = false;
    cancelRequested = false;
    showProgressModal = false;
    void refreshInputEstimates();
  }


  function metadataFromResponse(result: {
    title: string;
    author: string | null;
    language: string;
    publisher: string | null;
  }): JobMetadata {
    return {
      title: result.title,
      author: result.author ?? '',
      language: result.language,
      publisher: result.publisher ?? ''
    };
  }

  function openMetadataDialog(job: ConversionJob) {
    if (converting || savingMetadata || !job.metadata) {
      return;
    }

    editingMetadataJobId = job.id;
    editingTitle = job.metadata.title;
    editingAuthor = job.metadata.author;
    editingPublisher = job.metadata.publisher;
    metadataError = '';
    showMetadataDialog = true;
  }

  function closeMetadataDialog() {
    if (savingMetadata) {
      return;
    }
    showMetadataDialog = false;
    editingMetadataJobId = null;
    metadataError = '';
  }

  async function saveMetadataDialog() {
    if (savingMetadata || !editingMetadataJobId) {
      return;
    }

    const job = jobs.find((entry) => entry.id === editingMetadataJobId);
    if (!job || !job.outputPath) {
      metadataError = 'This book no longer has an output file to rebuild.';
      return;
    }

    const baseRequest: ConvertRequest = job.request ?? {
      input_path: job.path,
      output_path: job.outputPath,
      include_images: true,
      comic_mode: false,
      quiet: true,
      verbose: false
    };
    const rebuildRequest: ConvertRequest = {
      ...baseRequest,
      output_path: job.outputPath,
      api_key: null,
      cache_only: true,
      no_cache: false,
      title: editingTitle.trim() || null,
      author: editingAuthor.trim() || null,
      publisher: editingPublisher.trim() || null,
      quiet: true,
      verbose: false
    };

    savingMetadata = true;
    metadataError = '';
    try {
      const result = await TauriService.convertBook(rebuildRequest);
      updateJob(job.id, {
        outputPath: result.output_path,
        result,
        message: formatResult(result),
        metadata: metadataFromResponse(result),
        request: {
          ...baseRequest,
          title: rebuildRequest.title,
          author: rebuildRequest.author,
          publisher: rebuildRequest.publisher
        }
      });
      notify(`Updated metadata for ${basename(job.path)}.`, 'success');
      savingMetadata = false;
      closeMetadataDialog();
    } catch (error) {
      savingMetadata = false;
      metadataError = error instanceof Error ? error.message : String(error);
    }
  }

  function updateJob(id: string, patch: Partial<ConversionJob>) {
    jobs = jobs.map((job) => (job.id === id ? { ...job, ...patch } : job));
  }

  function basename(path: string): string {
    return path.split(/[\\/]/).pop() ?? path;
  }

  function isPdf(path: string): boolean {
    return /\.pdf$/i.test(path);
  }

  function deriveOutputPath(dir: string, inputPath: string, usedOutputs: Set<string>): string {
    const file = basename(inputPath).replace(/\.(pdf|cbz)$/i, '') || 'output';
    const separator = dir.includes('\\') ? '\\' : '/';
    const normalizedDir = dir.replace(/[\\/]+$/, '');

    // Queued books from different folders can share a basename; suffix instead
    // of letting the second conversion overwrite the first EPUB.
    let candidate = `${normalizedDir}${separator}${file}.epub`;
    let counter = 2;
    while (usedOutputs.has(candidate.toLowerCase())) {
      candidate = `${normalizedDir}${separator}${file}-${counter}.epub`;
      counter += 1;
    }
    return candidate;
  }

  function sortBy(column: SortColumn) {
    if (sortColumn === column) {
      sortDirection = sortDirection === 'asc' ? 'desc' : 'asc';
      return;
    }

    sortColumn = column;
    sortDirection = 'asc';
  }

  function handleTableSort(column: string) {
    if (column === 'file' || column === 'status' || column === 'output' || column === 'detail') {
      sortBy(column);
    }
  }

  function compareJobs(
    left: ConversionJob,
    right: ConversionJob,
    column: SortColumn,
    direction: 'asc' | 'desc'
  ): number {
    const multiplier = direction === 'asc' ? 1 : -1;

    if (column === 'status') {
      const statusRank: Record<ConversionJob['status'], number> = {
        pending: 0,
        running: 1,
        done: 2,
        error: 3
      };
      const result = (statusRank[left.status] - statusRank[right.status]) * multiplier;
      return result || compareText(basename(left.path), basename(right.path), multiplier);
    }

    const leftText = getSortText(left, column);
    const rightText = getSortText(right, column);
    const result = compareText(leftText, rightText, multiplier);
    return result || compareText(basename(left.path), basename(right.path), 1);
  }

  function getSortText(job: ConversionJob, column: SortColumn): string {
    if (column === 'file') {
      return basename(job.path);
    }
    if (column === 'output') {
      return job.outputPath || '';
    }
    return job.message || '';
  }

  function compareText(left: string, right: string, multiplier: number): number {
    return left.localeCompare(right, undefined, { numeric: true, sensitivity: 'base' }) * multiplier;
  }

  function handleWindowClose() {
    windowManager.close();
  }
  function handleWindowDrag() {
    windowManager.startDragging();
  }

  async function handleWindowShade() {
    isWindowShaded = await windowManager.toggleShade();
  }
</script>

<svelte:head>
  <title>{documentTitle}</title>
</svelte:head>

<div class="window-frame s7-root" class:window-unfocused={!windowFocused} style={windowStyle}>
  <TitleBar
    title={documentTitle}
    focused={windowFocused}
    closable
    shadeable
    draggable
    onclose={handleWindowClose}
    onshade={handleWindowShade}
    ondragstart={handleWindowDrag}
  />

  <UpdateNotice />

  {#if !isWindowShaded}

    {#if errorMessage}
      <ErrorBanner message={errorMessage} onclose={() => (errorMessage = '')} />
    {/if}

    <main class="app-content">
      <section class="file-panel">
        <div class="panel-header">
          <div class="header-actions">
            <Button onclick={chooseBookFiles}>Add Books</Button>
            <Button onclick={retryFailed} disabled={failedCount === 0 || converting}>Retry Failed</Button>
            <Button onclick={clearFinished} disabled={finishedCount === 0 || converting}>Clear Finished</Button>
          </div>
          <Button onclick={openSettingsDialog}>Settings...</Button>
        </div>

        <div class="file-table">
          <DataTable
            columns={tableColumns}
            sortKey={sortColumn}
            sortDirection={sortDirection}
            onSort={handleTableSort}
            empty={jobs.length === 0}
            emptyText="Drop PDF or CBZ books, or a folder of them, into this table, or click Add Books."
            emptyColspan={5}
            bodyClass={isDropActive ? 'drop-active' : ''}
          >
            {#each sortedJobs as job (job.id)}
              <tr>
                <td class="col-file">
                  <div class="file-cell">
                    <span class="file-icon" aria-hidden="true">
                      {#if isCbz(job.path)}
                        <ArchiveFileIcon alt="" size={16} />
                      {:else}
                        <PdfFileIcon alt="" size={16} />
                      {/if}
                    </span>
                    <span class="file-name" title={basename(job.path)}>{basename(job.path)}</span>
                  </div>
                </td>
                <td class="col-status">
                  <span class="status status-{job.status}">{job.status}</span>
                </td>
                <td class="col-output" title={job.outputPath || ''}>
                  {job.outputPath ? basename(job.outputPath) : '-'}
                </td>
                <td class="col-detail">
                  {#if job.metadata?.title}
                    <div
                      class="job-meta"
                      title={`${job.metadata.title}${job.metadata.author ? ` — by ${job.metadata.author}` : ''}`}
                    >
                      {job.metadata.title}{#if job.metadata.author}<span class="job-author">
                          — {job.metadata.author}</span
                        >{/if}
                    </div>
                  {/if}
                  <button
                    type="button"
                    class="detail-button"
                    title={job.status === 'error' ? 'Show the full error' : 'Show details'}
                    onclick={() => openJobDetails(job.id)}
                  >
                    <span class="sr-only">Details for {basename(job.path)}: </span>
                    {job.message || '-'}
                  </button>
                </td>
                <td class="col-remove">
                  <div class="row-actions">
                    {#if job.status === 'done' && job.metadata}
                      <Button
                        variant="icon"
                        title={`Edit metadata for ${basename(job.path)}`}
                        onclick={() => openMetadataDialog(job)}
                        disabled={converting || savingMetadata}
                      >
                        <EditIcon alt={`Edit metadata for ${basename(job.path)}`} size={16} />
                      </Button>
                    {/if}
                    <Button
                      variant="icon"
                      title={`Remove ${basename(job.path)} from queue`}
                      onclick={() => removeJob(job.id)}
                      disabled={converting || savingMetadata}
                    >
                      <TrashIcon alt={`Remove ${basename(job.path)}`} size={16} />
                    </Button>
                  </div>
                </td>
              </tr>
            {/each}
          </DataTable>
        </div>
        {#if estimateSummary}
          <p class="estimate-line">{estimateSummary}</p>
        {/if}
      </section>

      {#if $notifications.length > 0}
        <div class="notice-dock">
          <Notification notifications={$notifications} ondismiss={(id) => notifications.remove(id)} />
        </div>
      {/if}

      <section class="settings-panel">
        <div class="settings-row">
          <label class="output-dir-field">
            Output directory
            <div
              class="path-row output-drop-target"
              class:drop-armed={outputDirDropArmed}
              role="group"
              aria-label="Output directory drop target"
              bind:this={outputDropElement}
            >
              <TextInput bind:value={outputDir} placeholder="Next to each book" ariaLabel="Output directory" />
              <Button onclick={chooseOutputDirectory}>Choose</Button>
            </div>
          </label>
        </div>

        <div class="settings-footer">
          <div class="queue-meta">
            <div>Pending: {pendingCount} · Done: {doneCount}{failedCount > 0 ? ` · Failed: ${failedCount}` : ''}</div>
            {#if convertBlockedHint}
              <div class="convert-hint">{convertBlockedHint}</div>
            {/if}
          </div>
          <div class="settings-footer-actions">
            <BalloonHelp message={openTargetDisabled ? openTargetDisabledMessage : ''} position="top" delay={250}>
              <span>
                <Button onclick={openTargetFolder} disabled={openTargetDisabled}>Open Target Folder</Button>
              </span>
            </BalloonHelp>
            <BalloonHelp message={convertButtonHelp} position="top" delay={250}>
              <span>
                <Button variant="primary" onclick={convertAll} disabled={convertDisabled}>
                  <span class="convert-button-content">
                    <DownloadIcon alt={convertButtonLabel} size={14} />
                    {convertButtonLabel}
                  </span>
                </Button>
              </span>
            </BalloonHelp>
          </div>
        </div>
      </section>
    </main>
  {/if}

  {#if selectedJob}
    <JobDetailsDialog
      job={selectedJob}
      busy={converting}
      onclose={closeJobDetails}
      onretry={retryJob}
      onopen={openJobBook}
      onreveal={revealJobBook}
    />
  {/if}

  {#if showSettingsDialog}
    <ModalDialog width="500px" onclose={closeSettingsDialog}>
      <div class="settings-dialog">
        <h3>Settings</h3>
        <label>
          Mistral API key
          <TextInput
            type="password"
            bind:value={apiKeyInput}
            clearable
            placeholder={apiKeyStatus.stored
              ? 'Enter a new key to replace the saved one'
              : 'Enter your Mistral API key'}
          />
        </label>
        <div class="settings-dialog-meta">
          <p class="settings-dialog-hint">
            PDF pages are sent to Mistral for OCR and charged to your Mistral account. Uploaded files are deleted
            after OCR. CBZ books stay on this computer.
          </p>
          <p class="settings-dialog-hint">
            {#if apiKeyStatus.stored}
              A key is saved on this computer in a private file and is not shown in the window.
            {:else if apiKeyStatus.environment}
              Using the MISTRAL_API_KEY environment variable. Save a key here to use a different one.
            {:else}
              No key saved. PDF conversion needs a Mistral key; CBZ conversion is local.
            {/if}
          </p>
          <div class="settings-key-actions">
            <Button
              onclick={saveApiKey}
              disabled={apiKeyBusy || apiKeyInput.trim().length === 0}
            >
              Save Key
            </Button>
            {#if apiKeyStatus.stored}
              <Button onclick={removeSavedApiKey} disabled={apiKeyBusy}>Remove Saved Key</Button>
            {/if}
          </div>
          <button type="button" class="settings-link" onclick={openMistralApiKeysPage}>
            Open Mistral API keys ->
          </button>
        </div>
        <label class="language-field" for="settings-language">
          Book language
          <Dropdown id="settings-language" options={LANGUAGE_OPTIONS} bind:value={settingsDraft.language} />
        </label>
        <p class="settings-dialog-hint">
          Auto-detect uses the language found in the book and falls back to English. Choose a language to
          override it.
        </p>
        <div class="settings-dialog-toggle-row">
          <Checkbox
            checked={settingsDraft.includeImages}
            disabled={settingsDraft.comicMode}
            label="Include images"
            onchange={(checked: boolean) => (settingsDraft = { ...settingsDraft, includeImages: checked })}
          />
          <Checkbox checked={settingsDraft.comicMode} label="PDF comic mode" onchange={handleComicModeChange} />
          <Checkbox
            checked={settingsDraft.validate}
            label="Run epubcheck"
            onchange={(checked: boolean) => (settingsDraft = { ...settingsDraft, validate: checked })}
          />
        </div>
        <div class="settings-cache-row">
          <Checkbox
            checked={settingsDraft.cacheOcr}
            label="Cache OCR results on this computer"
            onchange={(checked: boolean) => (settingsDraft = { ...settingsDraft, cacheOcr: checked })}
          />
          <p class="settings-dialog-hint">
            A cached OCR result avoids another upload and charge when the same PDF is converted again. Turn this off
            for sensitive documents.
          </p>
        </div>
        <div class="settings-dialog-actions">
          <Button onclick={closeSettingsDialog}>Cancel</Button>
          <Button variant="primary" onclick={saveSettingsDialog}>Save</Button>
        </div>
      </div>
    </ModalDialog>
  {/if}

  {#if showMetadataDialog}
    <ModalDialog width="440px" onclose={closeMetadataDialog}>
      <div class="metadata-dialog">
        <h3>Book Metadata</h3>
        <label>
          Title
          <TextInput bind:value={editingTitle} placeholder="Detected title" />
        </label>
        <label>
          Author
          <TextInput bind:value={editingAuthor} placeholder="Detected author" />
        </label>
        <label>
          Publisher
          <TextInput bind:value={editingPublisher} placeholder="Detected publisher" />
        </label>
        <p class="metadata-hint">
          Saving rebuilds this EPUB from its cached OCR text without another OCR request. Clear a
          field to use the detected value.
        </p>
        {#if metadataError}
          <p class="metadata-error" role="alert">{metadataError}</p>
        {/if}
        <div class="metadata-actions">
          <Button onclick={closeMetadataDialog} disabled={savingMetadata}>Cancel</Button>
          <Button variant="primary" onclick={saveMetadataDialog} disabled={savingMetadata}>
            {savingMetadata ? 'Saving...' : 'Save & Rebuild'}
          </Button>
        </div>
      </div>
    </ModalDialog>
  {/if}

  {#if showProgressModal}
    <ModalDialog width="440px">
      <div class="progress-modal">
        <h3>Converting Files</h3>
        <p>{statusMessage}</p>
        <ProgressBar value={progressCurrent} max={progressTotal} height={16} ariaLabel="Conversion progress" />
        {#if stageTotal > 0}
          <p class="modal-stage">Stage {stageStep} of {stageTotal}</p>
        {/if}
        <p class="modal-meta">{progressCurrent} of {progressTotal} complete</p>
        <div class="progress-modal-actions">
          <Button onclick={requestCancelConversion} disabled={cancelRequested}>
            {cancelRequested ? 'Stopping...' : 'Cancel'}
          </Button>
        </div>
      </div>
    </ModalDialog>
  {/if}
</div>

<style>
  .window-frame {
    /* Monochrome System 7 defaults; the OS accent colors fetched at
       runtime override these via the inline style. */
    --system7-color-accent: #000;
    --system7-color-accent-text: #fff;
    --system7-color-highlight: #000;
    --system7-color-highlight-text: #fff;
    --system7-color-success: #000;
    --system7-color-error: #000;
    --system7-color-info: #000;
    box-sizing: border-box;
    width: 100vw;
    height: 100vh;
    overflow: hidden;
    background: #fff;
    border: 1px solid #000;
    box-shadow: 2px 2px 0 rgba(0, 0, 0, 0.2);
    display: flex;
    flex-direction: column;
  }

  .window-frame :global(.notification.success),
  .window-frame :global(.notification.error),
  .window-frame :global(.notification.info) {
    border-left: 2px solid var(--system7-color-ink, #000);
  }

  .notice-dock {
    isolation: isolate;
    flex: 0 0 auto;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .notice-dock :global(.notification) {
    position: static;
    right: auto;
    bottom: auto;
    max-width: none;
    width: auto;
    pointer-events: auto;
    border: 1px solid var(--system7-color-ink, #000);
    border-left: 2px solid var(--system7-color-ink, #000);
    border-radius: 0;
    box-shadow: none;
    padding: 6px 8px;
    animation: none;
  }

  .app-content {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 10px;
  }

  .file-panel,
  .settings-panel {
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 10px;
    min-height: 0;
  }

  .file-panel {
    flex: 1 1 0;
  }

  .settings-panel {
    flex: 0 0 auto;
  }

  .panel-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .header-actions {
    display: flex;
    gap: 8px;
  }

  h3 {
    margin: 0;
    font-weight: 700;
  }

  label {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  label :global(.sys7-text-input-wrap) {
    width: 100%;
  }

  label :global(.sys7-text-input) {
    width: 100%;
  }

  .path-row {
    display: grid;
    grid-template-columns: minmax(220px, 1fr) auto;
    gap: 6px;
    align-items: center;
  }

  .output-drop-target.drop-armed {
    outline: 2px dashed #365ea8;
    outline-offset: 2px;
    background: #eef4ff;
  }

  .settings-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
  }

  .output-dir-field {
    flex: 1 1 420px;
    min-width: 260px;
  }

  .settings-footer {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }

  .settings-footer-actions {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }

  .queue-meta {
    display: flex;
    flex-direction: column;
    gap: 2px;
    color: #444;
  }

  .estimate-line {
    margin: 0;
    color: #333;
  }

  .convert-hint {
    color: #333;
    white-space: pre-line;
  }

  .convert-button-content {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }

  .file-table {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    width: 100%;
    border: 1px solid #000;
  }

  .file-table :global(.s7-data-table-body-container.drop-active) {
    background: #eef4ff;
    outline: 2px dashed #365ea8;
    outline-offset: -3px;
  }

  .col-file {
    width: 30%;
  }

  .col-status {
    width: 11%;
  }

  .col-output {
    width: 26%;
  }

  .col-detail {
    width: 23%;
  }

  .col-remove {
    width: 6%;
    text-align: right;
  }

  .file-cell {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .file-icon {
    width: 16px;
    text-align: center;
  }

  .file-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .col-output,
  .col-detail {
    overflow-wrap: anywhere;
  }

  .detail-button {
    display: block;
    width: 100%;
    padding: 0;
    border: none;
    background: none;
    color: inherit;
    font: inherit;
    line-height: inherit;
    text-align: left;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    cursor: pointer;
  }

  .detail-button:hover {
    text-decoration: underline;
  }

  .detail-button:focus-visible {
    outline: 1px dotted var(--system7-color-focus-ring, var(--system7-color-accent, #000));
    outline-offset: 1px;
  }

  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    margin: -1px;
    padding: 0;
    overflow: hidden;
    clip: rect(0, 0, 0, 0);
    white-space: nowrap;
    border: 0;
  }

  .job-meta {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .job-author {
    margin-left: 4px;
    color: #444;
  }

  .row-actions {
    display: flex;
    justify-content: flex-end;
    align-items: center;
    gap: 4px;
  }

  .metadata-dialog {
    padding: 12px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .metadata-hint {
    margin: 0;
    color: #444;
  }

  .metadata-error {
    margin: 0;
    color: #b32020;
  }

  .metadata-actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
  }

  .status {
    text-transform: uppercase;
    font-weight: 700;
    letter-spacing: 0.05em;
  }

  .status-pending {
    color: #4f4f4f;
  }

  .status-running {
    color: #1e5bb8;
  }

  .status-done {
    color: #1a7a3b;
  }

  .status-error {
    color: #b32020;
  }

  .progress-modal {
    padding: 12px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .progress-modal p {
    margin: 0;
  }

  .progress-modal-actions {
    display: flex;
    justify-content: flex-end;
  }

  .modal-meta {
    color: #333;
  }

  .modal-stage {
    color: #333;
  }

  .settings-dialog {
    padding: 12px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .settings-dialog-hint {
    margin: 0;
    color: #444;
  }

  .settings-dialog-meta {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .settings-key-actions {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
    align-items: center;
    margin: 4px 0;
  }

  .settings-link {
    align-self: flex-start;
    border: none;
    background: transparent;
    padding: 0;
    font: inherit;
    color: #000;
    text-decoration: underline;
    cursor: pointer;
  }

  .settings-link:hover {
    text-decoration: none;
  }

  .settings-dialog-toggle-row {
    display: flex;
    gap: 16px;
    flex-wrap: wrap;
    align-items: center;
  }

  .settings-cache-row {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .language-field :global(.sys7-dropdown) {
    width: 100%;
  }

  .settings-dialog-actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
  }

  @media (max-width: 700px) {
    .panel-header,
    .settings-row,
    .settings-footer,
    .settings-footer-actions,
    .header-actions,
    .settings-dialog-toggle-row {
      flex-wrap: wrap;
    }

    .panel-header,
    .settings-row,
    .settings-footer {
      align-items: flex-start;
    }

    .output-dir-field {
      flex: 0 0 auto;
      width: 100%;
      min-width: 0;
    }

    .path-row {
      grid-template-columns: minmax(0, 1fr) auto;
    }

    .col-status {
      width: 14%;
    }

    .col-detail {
      width: 23%;
    }

    .col-remove {
      width: 12%;
    }
  }
</style>
