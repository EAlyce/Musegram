/**
 * Musegram Panel — shared types (local-only module).
 */

export interface PanelAdmin {
  userId: number;
  note?: string;
  addedAt: number;
}

export interface PanelConfig {
  /** Master switch. When false the bot + HTTP server stay down. */
  enabled: boolean;
  /** Bot API token for the companion management bot. */
  botToken: string;
  /** Public HTTPS base URL that Telegram WebApp can open (e.g. https://panel.example.com). */
  publicBaseUrl: string;
  /** Local HTTP bind host. */
  bindHost: string;
  /** Local HTTP bind port. */
  bindPort: number;
  /** HMAC secret for panel session tokens (auto-generated). */
  sessionSecret: string;
  /** Extra admins who may open the WebApp (owner is always allowed). */
  admins: PanelAdmin[];
  /** Optional display name override shown in the WebApp header. */
  displayName: string;
  updatedAt: number;
  /** Tunnel mode: "auto" (default: custom HTTPS if set, else cloudflared quick tunnel) | "manual" | "cloudflare" | "off" */
  tunnelMode: "auto" | "manual" | "cloudflare" | "off";
  /** Last known cloudflare tunnel URL (read-only). */
  tunnelUrl: string;
  /** Auto-provisioned panel bot username (without @). */
  botUsername: string;
  /** Auto-provisioned panel bot numeric id. */
  botId: number;
  /** When the panel bot was auto-provisioned (ms epoch, 0 = never). */
  provisionedAt: number;
  /** Last BotFather provisioning attempt (ms epoch, rate limit). */
  lastProvisionAttemptAt: number;
  /** Reply-keyboard layout version already pushed to the owner chat (0 = never). */
  replyKeyboardVersion: number;
  /** App (APK) pairing secret; empty = app login disabled. Local-only, file is 600. */
  appTokenSecret: string;
  /** When the app pairing secret was generated (ms epoch, 0 = never). */
  appTokenCreatedAt: number;
  fallbackTunnelEnabled: boolean;
}

export type PanelFieldType =
  | "section"
  | "status"
  | "action"
  | "string"
  | "number"
  | "boolean"
  | "select"
  | "textarea"
  | "json"
  | "password"
  | "provider-list"
  | "prompt-map"
  | "tag-list"
  | "user-list";

export interface PanelSettingField {
  key: string;
  label: string;
  type: PanelFieldType;
  description?: string;
  placeholder?: string;
  options?: Array<{ value: string; label: string }>;
  default?: unknown;
  /** Hide value in UI responses (still writable). */
  secret?: boolean;
  /**
   * Read-only display: "status" fields are always read-only (label left,
   * current value right); for string/textarea this renders a disabled
   * input that never hot-saves (e.g. a task list summary).
   */
  readonly?: boolean;
  required?: boolean;
  min?: number;
  max?: number;
  /** Numeric step; defaults to 1 (0.1 for small ranges). */
  step?: number;
  /** Max string length; defaults by field type. */
  maxLength?: number;
  /** For provider-list: pipe-separated columns to show */
  providerColumns?: string;
  /** For provider-list: label for add button */
  providerAddLabel?: string;
  /** For prompt-map: placeholder for key/short name */
  promptKeyPlaceholder?: string;
  /** For prompt-map: placeholder for value/prompt */
  promptValuePlaceholder?: string;
  /** For tag-list: placeholder */
  tagPlaceholder?: string;
  /** For tag-list: whether tags can be duplicated */
  tagAllowDuplicates?: boolean;
  /**
   * Temporarily inactive while another field equals a value: the panel
   * folds the field away (animated) and disables its controls. The
   * controlling field itself stays operable. Backend write interception
   * stays whatever the provider's setValues implements.
   */
  disabledWhen?: { key: string; equals?: unknown; hint?: string };
  /**
   * Collapse (fold away with animation) this field while a controlling
   * field equals a value. An array folds when any condition matches.
   * Purely presentational.
   */
  collapseWhen?:
    | { key: string; equals?: unknown }
    | Array<{ key: string; equals?: unknown }>;
  /** For user-list: hide per-item remove (read-only list). */
  userListReadonly?: boolean;
  /** For user-list: count unit label. */
  userListCountUnit?: string;
  /** For user-list: show a clear-all button (confirm dialog, PUTs empty list). */
  userListClearable?: boolean;
  /** For user-list clear dialog: consequence text shown before confirming. */
  userListClearHint?: string;
  /**
   * For user-list: refresh click PUTs { __avatar_refresh: key } so the
   * provider force-rechecks avatars of members without one (bypassing
   * negative cache) and returns values.avatar_refresh_stats
   * { field, checked, hit, missing, pending, floodWaitSec } for the toast.
   */
  userListAvatarCheck?: boolean;

  /** Static choices for a string/tag-list field: renders an iOS bottom
   *  picker sheet instead of forcing the user to type the value.
   *  A manual-entry row stays in the sheet as fallback. */
  pickOptions?: Array<{ value: string; label: string; sub?: string; badge?: string }>;
  /** Dynamic choices fetched from the account's dialogs when the
   *  picker opens: chats (all) / groups / channels / users. */
  pickSource?: "chats" | "groups" | "channels" | "users";
  /** Label for the manual-entry fallback row in the picker sheet. */
  pickManualLabel?: string;
  actionLabel?: string;
  actionConfirm?: string;
  actionPickOptions?: Array<{ value: string; label: string; sub?: string; badge?: string }>;
  actionPickTitle?: string;
  actionDanger?: boolean;
  actionConfirmInput?: string;
}

export interface PanelSettingsProvider {
  /** Stable unique id, e.g. "prefix" / "status" / "acn". */
  id: string;
  title: string;
  description?: string;
  /** Grouping label in the settings list. */
  category?: string;
  /**
   * Always list this provider in Settings, even when its id is not a
   * loaded plugin (built-in service configs such as OpenList).
   */
  alwaysShow?: boolean;
  getSchema: () => PanelSettingField[] | Promise<PanelSettingField[]>;
  getValues: () => Record<string, unknown> | Promise<Record<string, unknown>>;
  setValues: (
    patch: Record<string, unknown>,
  ) => void | Promise<void>;
}

export interface PanelSession {
  userId: number;
  username?: string;
  firstName?: string;
  exp: number;
}

export interface PanelStatusSnapshot {
  enabled: boolean;
  botConfigured: boolean;
  botRunning: boolean;
  httpRunning: boolean;
  publicBaseUrl: string;
  bind: string;
  adminCount: number;
  ownerId: number | null;
  version: string;
  pluginCount: number;
  commandCount: number;
  builtinCount: number;
  prefixes: string[];
  /** 最近一次 setChatMenuButton 是否成功 */
  menuButtonBound: boolean;
  /** 已绑定的 https URL；未绑定时为空字符串 */
  menuButtonUrl: string;
  /** 最近一次失败原因（成功时无） */
  menuButtonError?: string;
  displayName: string;
  /** 进程运行时长（秒） */
  uptimeSec: number;
  botUsername: string;
  /** MTProto 连接探活（自动刷新时缓存 30 秒，手动刷新强制探活） */
  mtproto: { connected: boolean | null; label: string };
  /** 系统资源 + Musegram 进程占用（每次请求现场采样） */
  resources: import("./systemResources").SystemResources;
  /** 工作台队列窗口（主页）：Running/Pending/Waiting 任务，无任务为空数组 */
  workbench?: Array<Record<string, unknown>>;
  workbenchFloodWait?: number;
  tunnelKind: "cloudflare" | "fallback" | null;
  fallbackTunnelEnabled: boolean;
}

export interface TpmRemotePlugin {
  name: string;
  url: string;
  desc: string;
  status: "installed" | "local" | "remote" | "disabled";
  /** Auto side-effect plugin: installs disabled, explicit enable only. */
  auto?: boolean;
  autoKinds?: string[];
  /** Lazy stub registered but body not loaded yet (pure-command plugins). */
  lazy?: boolean;
  loaded?: boolean;
  source?: "official" | "custom";
  /** Owning source id; "local" for plugins in no source manifest. */
  sourceId?: string;
  sourceName?: string;
  author?: string;
  permissions?: string[];
  conflictWithOfficial?: boolean;
  minMusegramVersion?: string;
  localVersion?: string | null;
  remoteVersion?: string | null;
  thirdParty?: boolean;
  hasUpdate?: boolean;
}

export interface TpmPluginSource {
  id: string;
  name: string;
  author: string;
  homepage?: string;
  description?: string;
  url: string;
  official: boolean;
  legacy: boolean;
  formatVersion: number;
  pluginCount: number;
  error?: string;
  warnings: string[];
}

export interface TpmInstalledPlugin {
  name: string;
  enabled: boolean;
  auto?: boolean;
  autoKinds?: string[];
  url?: string;
  desc?: string;
  updatedAt?: number;
  hasFile: boolean;
  fileSize?: number;
  localVersion?: string | null;
  remoteVersion?: string | null;
  thirdParty?: boolean;
  hasUpdate?: boolean;
  sourceId?: string;
  sourceName?: string;
  author?: string;
  permissions?: string[];
}

export interface TpmBuiltinPlugin {
  name: string;
  label: string;
  desc: string;
  commands: string[];
  core: boolean;
  selfUse: boolean;
  auto: boolean;
  enabled: boolean;
}

export interface HelpCommandInfo {
  command: string;
  aliases: string[];
  description: string;
  handlers: string[];
  hasCron: boolean;
  pluginName?: string;
  isSystem: boolean;
}

export interface LoadedPluginInfo {
  name: string;
  commands: string[];
  description: string;
  isSystem: boolean;
  hasSettings: boolean;
  hasCron: boolean;
}
