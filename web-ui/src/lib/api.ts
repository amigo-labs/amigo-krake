// REST + WebSocket client for the Krake API
import type { LinkSuggestion } from "./pluginSuggest";
import type { Download } from "./stores";
import { authRequired, setupRequired, wsConnected } from "./stores";

const API_BASE = "/api/v1";

// ========================================
// UNIFIED REQUEST HELPER
// ========================================

export class ApiError extends Error {
  constructor(
    public status: number,
    public body: { error?: string },
  ) {
    super(body?.error || `HTTP ${status}`);
    this.name = "ApiError";
  }
}

async function api<T>(method: string, path: string, body?: unknown): Promise<T> {
  const opts: RequestInit = { method, credentials: "same-origin" };
  if (body !== undefined) {
    opts.headers = { "Content-Type": "application/json" };
    opts.body = JSON.stringify(body);
  }
  const res = await fetch(`${API_BASE}${path}`, opts);
  if (!res.ok) {
    const errorBody = await res.json().catch(() => ({}));
    // Global auth / setup interceptors — let App.svelte flip to the right
    // page automatically instead of every caller re-implementing this.
    if (res.status === 401) {
      authRequired.set(true);
    } else if (res.status === 503 && errorBody?.error === "setup_required") {
      setupRequired.set(true);
    }
    throw new ApiError(res.status, errorBody);
  }
  if (res.status === 204) return undefined as T;
  return res.json();
}

// ========================================
// REST API
// ========================================

export const getStatus = () => api<{ status: string; version: string }>("GET", "/status");
export const getStats = () => api<{ active_downloads: number; speed_bytes_per_sec: number; queued: number; completed: number }>("GET", "/stats");
export const getDownloads = () => api<Download[]>("GET", "/downloads");
export const addDownload = (url: string, filename?: string) => api<{ id: string }>("POST", "/downloads", { url, filename });
export const addBatch = (urls: string[]) =>
  api<{ ids: string[]; errors?: string[] }>("POST", "/downloads/batch", { urls });
export const pauseDownload = (id: string) => api<void>("PATCH", `/downloads/${id}`, { action: "pause" });
export const resumeDownload = (id: string) => api<void>("PATCH", `/downloads/${id}`, { action: "resume" });
export const retryDownload = (id: string) => api<void>("PATCH", `/downloads/${id}`, { action: "retry" });
export const deleteDownload = (id: string) => api<void>("DELETE", `/downloads/${id}`);

export interface BatchOutcome {
  ok: string[];
  failed: { id: string; error: string }[];
}

/** Apply one action to many downloads in a single request. */
export const batchUpdateDownloads = (ids: string[], action: "pause" | "resume" | "retry") =>
  api<BatchOutcome>("PATCH", "/downloads/batch", { ids, action });

export const batchDeleteDownloads = (ids: string[]) =>
  api<BatchOutcome>("DELETE", "/downloads/batch", { ids });
export const getQueue = () => api<Download[]>("GET", "/queue");
export const reorderQueue = (ids: string[]) => api<void>("PATCH", "/queue/reorder", { ids });
export const getHistory = () => api<Download[]>("GET", "/history");
export const clearHistory = () => api<void>("DELETE", "/history");
export const getPlugins = () => api<Plugin[]>("GET", "/plugins");
/** Plugins that handle `urls` better than the installed ones (plugin-suggest-on-add). */
export const suggestPlugins = (urls: string[]) =>
  api<{ suggestions: LinkSuggestion[] }>("POST", "/plugins/suggest", { urls }).then((r) => r.suggestions);
export const setPluginEnabled = (id: string, enabled: boolean) =>
  api<void>("PATCH", `/plugins/${encodeURIComponent(id)}`, { enabled });
export interface MarketplaceEntry {
  id: string;
  name: string;
  version: string;
  description: string;
  author: string;
  tags: string[];
  installed: boolean;
  /** Host-API major the plugin targets. */
  api_version: number;
  /** Hosts the plugin may reach; `null` = unscoped (any public host). */
  domains: string[] | null;
}

export interface CoreUpdateInfo {
  current_version: string;
  latest_version: string | null;
  update_available: boolean;
  release_notes: string | null;
  /** "Server", "Docker", or "tauri" in the desktop app. */
  distribution?: string;
  /** Desktop app: false for debug builds and `.deb` / `.rpm` installs (AC-16). */
  can_self_update?: boolean;
  // Desktop app only (spec desktop-app, AC-17); absent on a plain server.
  /** Version downloaded in this run; takes effect at the next start. */
  pending_restart?: string | null;
  update_mode?: UpdateMode;
  update_mode_chosen?: boolean;
}

export interface PluginUpdate {
  plugin_id: string;
  current_version: string | null;
  available_version: string;
  is_new: boolean;
  /** Hosts the new version may reach; `null` = unscoped. */
  declared_domains: string[] | null;
  /** Hosts the update adds (`["*"]` = drops its allowlist); `null` = none. */
  added_domains: string[] | null;
  /** Never auto-applied; must be confirmed with `approve`. */
  requires_approval: boolean;
}

export interface UpdateCheck {
  core: CoreUpdateInfo;
  plugins: PluginUpdate[];
}

/** The desktop app's update choice (spec desktop-app, AC-25 to AC-35). */
export type UpdateMode = "auto" | "notify" | "off";

/** `GET /updates/mode`; answers 404 outside the desktop app (AC-34). */
export interface DesktopModeState {
  /** The effective choice. */
  update_mode: UpdateMode;
  update_mode_chosen: boolean;
  /** No choice stored and the first-start question not closed in this run. */
  question_pending: boolean;
  can_self_update: boolean;
  pending_restart: string | null;
  /** A version waiting to be announced ("notify"), or null. */
  announcement: string | null;
  /** false when `PUT /updates/mode` could not store the choice. */
  saved?: boolean;
}

/** `POST /updates/core` answers `{"status":"ready","version":"…"}` in the desktop app. */
export interface CoreApplyResult {
  status?: string;
  version?: string;
  [key: string]: unknown;
}

export const checkUpdates = () => api<UpdateCheck>("GET", "/updates/check");
export const listAvailablePlugins = () =>
  api<MarketplaceEntry[]>("GET", "/updates/plugins/available");
export const applyCoreUpdate = () => api<CoreApplyResult | undefined>("POST", "/updates/core");
export const getUpdateMode = () => api<DesktopModeState>("GET", "/updates/mode");
export const setUpdateMode = (mode: UpdateMode) =>
  api<DesktopModeState>("PUT", "/updates/mode", { mode });
/** The first-start question was closed without a choice (AC-26). */
export const dismissUpdateQuestion = () =>
  api<DesktopModeState>("PUT", "/updates/mode", { dismissed: true });
/** Later, Escape, close or a successful Install of an announcement (AC-35). */
export const markUpdateAnnounced = (version: string) =>
  api<DesktopModeState>("POST", "/updates/announced", { version });
export const getSystemInfo = () => api<unknown>("GET", "/system-info");

// ========================================
// PLUGIN UPDATES (audit finding #33)
// ========================================
// Installing always, and updating when it widens a plugin's domains, needs
// the user's explicit approval — the server answers 428 without it. Only pass
// `approve` after showing the user the domains.
export const updatePlugin = (id: string, approve = false) =>
  api<unknown>("POST", `/updates/plugins/${encodeURIComponent(id)}`, {
    approve_permissions: approve,
  });
export const installPlugin = (id: string, approve: boolean) =>
  api<{ id: string; version: string }>(
    "POST",
    `/updates/plugins/${encodeURIComponent(id)}/install`,
    { approve_permissions: approve },
  );

// ========================================
// SETUP / LOGIN / PAIRING
// ========================================

export interface SetupStatus {
  needs_setup: boolean;
  needs_pin: boolean;
}
export const getSetupStatus = () => api<SetupStatus>("GET", "/setup/status");

export interface CompleteSetupBody {
  username: string;
  password: string;
}
/** Change the admin username, password or both (spec change-credentials). */
export const changeAccount = (body: { username?: string; password?: string }) =>
  api<{ username: string }>("PUT", "/account", body);

export async function completeSetup(body: CompleteSetupBody, pin?: string): Promise<unknown> {
  const opts: RequestInit = {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  };
  if (pin) {
    (opts.headers as Record<string, string>)["X-Setup-Pin"] = pin;
  }
  const res = await fetch(`${API_BASE}/setup/complete`, opts);
  if (!res.ok) throw new ApiError(res.status, await res.json().catch(() => ({})));
  return res.json();
}

export const login = (username: string, password: string) =>
  api<{ ok: boolean; username: string }>("POST", "/login", { username, password });
export const logout = () => api<unknown>("POST", "/logout");
export const me = () =>
  api<{ kind: string; username?: string; token_name?: string }>("GET", "/me");

export interface PendingPairing {
  id: string;
  device_name: string;
  source_ip: string;
  user_agent: string;
  fingerprint: string;
  created_at: number;
}
export const listPendingPairings = () =>
  api<PendingPairing[]>("GET", "/pairing/pending");
export const approvePairing = (id: string) =>
  api<unknown>("POST", "/pairing/approve", { id });
export const denyPairing = (id: string) =>
  api<unknown>("POST", "/pairing/deny", { id });

// Re-export Download from stores (single source of truth — audit M6)
export type { Download } from "./stores";

export interface Plugin {
  id: string;
  name: string;
  version: string;
  url_pattern: string;
  enabled: boolean;
  api_version?: number;
  /** `domains: null` (or absent) = unscoped: may reach any public host. */
  permissions?: { domains?: string[] | null };
}

export async function importDlc(file: File) {
  const formData = new FormData();
  formData.append("file", file);
  const res = await fetch(`${API_BASE}/downloads/container`, {
    method: "POST",
    body: formData,
  });
  if (!res.ok) throw new ApiError(res.status, await res.json().catch(() => ({})));
  return res.json();
}

export const uploadNzb = (nzbData: string) => api<{ id: string }>("POST", "/downloads/nzb", { nzb_data: nzbData });

export const submitFeedback = (data: {
  type: "bug" | "feature" | "crash";
  title: string;
  description: string;
  include_system_info?: boolean;
  error_context?: { download_id?: string; error_message?: string; url?: string };
}) => api<unknown>("POST", "/feedback", data);

// ========================================
// CAPTCHA
// ========================================

export const getPendingCaptchas = () => api<unknown[]>("GET", "/captcha/pending");
export const solveCaptcha = (id: string, answer: string) => api<void>("POST", `/captcha/${id}/solve`, { answer });
export const cancelCaptcha = (id: string) => api<void>("POST", `/captcha/${id}/cancel`);

// ========================================
// WEBHOOKS
// ========================================

export const getWebhooks = () => api<any[]>("GET", "/webhooks");
export const createWebhook = (webhook: { name: string; url: string; secret?: string; events: string[] }) =>
  api<unknown>("POST", "/webhooks", webhook);
export const deleteWebhook = (id: string) => api<void>("DELETE", `/webhooks/${id}`);
export const testWebhook = (id: string) => api<{ status: number }>("POST", `/webhooks/${id}/test`);

// ========================================
// WEBSOCKET
// ========================================

/** A raw WebSocket message; `lib/wsEvents.ts` owns its shape. */
export type WsMessage = unknown;

export function connectWebSocket(
  onMessage: (msg: WsMessage) => void
): { close: () => void } {
  let reconnectDelay = 1000;
  let currentWs: WebSocket | null = null;
  let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
  let closed = false;

  function connect(): void {
    if (closed) return;
    const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
    const ws = new WebSocket(`${protocol}//${window.location.host}${API_BASE}/ws`);
    currentWs = ws;

    ws.onopen = () => {
      reconnectDelay = 1000;
      wsConnected.set(true);
    };

    ws.onmessage = (event) => {
      try {
        const msg = JSON.parse(event.data) as WsMessage;
        onMessage(msg);
      } catch (e) {
        console.warn("WebSocket: failed to parse message:", e);
      }
    };

    ws.onclose = () => {
      wsConnected.set(false);
      if (!closed) {
        reconnectTimer = setTimeout(() => connect(), reconnectDelay);
        reconnectDelay = Math.min(reconnectDelay * 2, 30000);
      }
    };
  }

  connect();

  return {
    close() {
      closed = true;
      clearTimeout(reconnectTimer);
      currentWs?.close();
    },
  };
}

// ========================================
// USENET
// ========================================

export const getUsenetServers = () => api<any[]>("GET", "/usenet/servers");
export const addUsenetServer = (server: {
  name: string; host: string; port: number; ssl: boolean;
  username: string; password: string; connections: number; priority: number;
}) => api<unknown>("POST", "/usenet/servers", server);
export const deleteUsenetServer = (id: string) => api<void>("DELETE", `/usenet/servers/${id}`);
export const getUsenetDownloads = () => api<Download[]>("GET", "/downloads/usenet");
export const getNzbWatchDir = () => api<{ path: string }>("GET", "/usenet/watch-dir");
export const setNzbWatchDir = (path: string) => api<{ path: string }>("POST", "/usenet/watch-dir", { path });

// ========================================
// UNIFIED CONFIG
// ========================================

export interface AppConfig {
  download_dir: string;
  temp_dir: string;
  max_concurrent_downloads: number;
  bandwidth: {
    global_limit: number;
    http_limit: number;
    usenet_limit: number;
    schedule_enabled: boolean;
    schedules: { name: string; start: string; end: string; limit: number }[];
  };
  http: {
    max_chunks_per_download: number;
    max_connections_per_host: number;
    user_agent: string;
    timeout_connect_secs: number;
    timeout_read_secs: number;
  };
  usenet: {
    par2_repair: boolean;
    auto_unrar: boolean;
    delete_archives_after_extract: boolean;
    delete_par2_after_repair: boolean;
    selective_par2: boolean;
    sequential_postprocess: boolean;
  };
  retry: {
    max_retries: number;
    base_delay_secs: number;
    max_delay_secs: number;
  };
  features: {
    usenet: boolean;
    rss_feeds: boolean;
    server_stats: boolean;
  };
  server: {
    bind: string;
    /** Who must log in: always, private, never (spec local-auth-bypass). */
    auth_mode?: string;
    /** Set when KRAKE_AUTH_MODE fixes the mode. */
    auth_mode_from_env?: boolean;
    /** The admin username; changed only through `changeAccount`. */
    admin_username?: string | null;
    [key: string]: unknown;
  };
  [key: string]: unknown;
}

export const getConfig = () => api<AppConfig>("GET", "/config");
export const putConfig = (config: AppConfig) => api<AppConfig>("PUT", "/config", config);

// ========================================
// RSS FEEDS
// ========================================

export const getRssFeeds = () => api<any[]>("GET", "/rss");
export const addRssFeed = (feed: { name: string; url: string; category: string; interval_minutes: number }) =>
  api<unknown>("POST", "/rss", feed);
export const deleteRssFeed = (id: string) => api<void>("DELETE", `/rss/${id}`);

// ========================================
// HELPERS
// ========================================

export function formatBytes(bytes: number): string {
  // 1024-based division needs IEC labels (KiB, not KB). The index must be
  // clamped: fractional speeds (< 1 B/s) make Math.log negative and used to
  // index units[-1], rendering "NaN undefined"; values beyond TiB would
  // overflow the array the same way.
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  if (!Number.isFinite(bytes) || bytes < 1) return "0 B";
  const i = Math.min(units.length - 1, Math.floor(Math.log(bytes) / Math.log(1024)));
  return `${(bytes / Math.pow(1024, i)).toFixed(i > 0 ? 1 : 0)} ${units[i]}`;
}

export function formatSpeed(bytesPerSec: number): string {
  return `${formatBytes(bytesPerSec)}/s`;
}

export function formatRelativeTime(isoString: string): string {
  const date = new Date(isoString);
  const now = Date.now();
  const diff = now - date.getTime();
  if (diff < 0) return "just now";
  const secs = Math.floor(diff / 1000);
  if (secs < 60) return "just now";
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  if (days < 7) return `${days}d ago`;
  return date.toLocaleDateString();
}
