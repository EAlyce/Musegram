import { Api, TelegramClient } from "teleproto";
import type { EventBuilder } from "teleproto/events/common";
import type { GenerationContext } from "./generationContext";

export interface PluginRuntimeContext {
  generation: number;
  signal: AbortSignal;
  lifecycle: GenerationContext;
}

type CronTask = {
  cron: string;
  description: string;
  handler: (client: TelegramClient) => Promise<void>;
};

type PluginDescription =
  | string
  | ((...args: unknown[]) => string | void)
  | ((...args: unknown[]) => Promise<string | void>);

/**
 * Panel Settings Adapter interface.
 * Plugins can implement this to provide their own settings UI in the Panel.
 * The adapter is auto-discovered when the plugin is loaded.
 */
export interface PanelSettingsAdapter {
  /** Unique ID for this adapter (typically plugin name) */
  id: string;
  /** Human-readable title shown in Panel settings list */
  title: string;
  /** Optional description */
  description?: string;
  /** Category for grouping: "系统" | "插件配置" | "权限" | "其他" */
  category?: string;
  /** Optional icon emoji */
  icon?: string;
  /** Return the JSON schema for settings form */
  getSchema(): PanelSettingField[] | Promise<PanelSettingField[]>;
  /** Return current values (secrets should be masked) */
  getValues(): Record<string, unknown> | Promise<Record<string, unknown>>;
  /** Apply partial updates */
  setValues(patch: Record<string, unknown>): void | Promise<void>;
}

/** Field definition for panel settings form */
export interface PanelSettingField {
  key: string;
  label: string;
  type: PanelFieldType;
  description?: string;
  placeholder?: string;
  options?: Array<{ value: string; label: string }>;
  default?: unknown;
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
  /** For string/textarea: max input length (frontend maxlength + server cap) */
  maxLength?: number;
  /** For provider-list: pipe-separated columns */
  providerColumns?: string;
  /** For provider-list: add button label */
  providerAddLabel?: string;
  /** For prompt-map: placeholder for key/short name */
  promptKeyPlaceholder?: string;
  /** For prompt-map: placeholder for value/prompt */
  promptValuePlaceholder?: string;
  /** For tag-list: placeholder */
  tagPlaceholder?: string;
  /** For tag-list: whether tags can be duplicated */
  tagAllowDuplicates?: boolean;

  /** Static choices for a string/tag-list field: renders an iOS bottom
   *  picker sheet instead of forcing the user to type the value.
   *  A manual-entry row stays in the sheet as fallback. */
  pickOptions?: Array<{ value: string; label: string; sub?: string; badge?: string }>;
  /** Dynamic choices fetched from the account's dialogs when the
   *  picker opens: chats (all) / groups / channels / users. */
  pickSource?: "chats" | "groups" | "channels" | "users";
  /** Label for the manual-entry fallback row in the picker sheet. */
  pickManualLabel?: string;
  /**
   * Temporarily inactive while another field equals a value: the panel
   * folds the field away (animated, same as collapseWhen) and disables
   * its controls, so inactive settings of every type stay out of the
   * way instead of only greying out. The controlling field itself stays
   * operable. Backend write interception stays whatever the provider's
   * setValues implements.
   */
  disabledWhen?: { key: string; equals?: unknown; hint?: string };
  /**
   * Collapse (fold away with animation) this field while a controlling field
   * equals a value — for numeric sub-settings whose feature is off. An array
   * folds when any condition matches. Purely presentational: the backend
   * write policy stays whatever the provider's setValues implements.
   */
  collapseWhen?: { key: string; equals?: unknown } | Array<{ key: string; equals?: unknown }>;
  /** For user-list: hide per-item remove (read-only list, e.g. recent PM log). */
  userListReadonly?: boolean;
  /** For user-list: count unit label (default 人, e.g. 条 for logs). */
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
  /** For action: button text (default label). Click PUTs { __action: key };
   *  provider setValues runs it and getValues reflects the result in
   *  status fields; values.__action_result is shown as toast. */
  actionLabel?: string;
  /** For action: confirm dialog text before running (dangerous ops). */
  actionConfirm?: string;
  /** For action: pick a target from a bottom sheet first; the picked
   *  value is sent as __action_arg. */
  actionPickOptions?: Array<{ value: string; label: string; sub?: string; badge?: string }>;
  /** For action: picker sheet title (default field label). */
  actionPickTitle?: string;
  /** For action: render the button as destructive (red). */
  actionDanger?: boolean;
  /** For action with actionPickOptions: require typing the picked
   *  value exactly to confirm (dangerous ops); sent as
   *  __action_confirm. Text may contain {value}. */
  actionConfirmInput?: string;
}

/** Supported field types */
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

type PluginEventHandler = {
  event?: EventBuilder;
  handler: (event: unknown) => Promise<void>;
};

let cmdIgnoreEdited = true;

export function initPluginBaseConfig(): void {
  try {
    const raw = process.env.MUSEGRAM_CMD_IGNORE_EDITED;
    if (raw !== undefined && raw !== "") {
      cmdIgnoreEdited = !!JSON.parse(raw);
    }
  } catch {
    console.warn(
      `[CMD_IGNORE_EDITED] 环境变量 MUSEGRAM_CMD_IGNORE_EDITED 不是有效 JSON 值，使用默认值 true。` +
        `收到的值: "${process.env.MUSEGRAM_CMD_IGNORE_EDITED}"`
    );
  }
  console.log(
    `[CMD_IGNORE_EDITED] 命令监听忽略编辑的消息: ${cmdIgnoreEdited} (可使用环境变量 MUSEGRAM_CMD_IGNORE_EDITED 覆盖)`
  );
}

abstract class Plugin {
  name?: string;
  ignoreEdited?: boolean = cmdIgnoreEdited;
  abstract description: PluginDescription;
  abstract cmdHandlers: Record<
    string,
    (msg: Api.Message, trigger?: Api.Message) => Promise<void>
  >;
  /**
   * Alias command keys that stay dispatchable but are not listed in
   * help / panel command lists (only the main name is shown).
   * e.g. help plugin hides "h", sendLog hides "logs"/"log".
   */
  hiddenCommands?: string[];
  listenMessageHandlerIgnoreEdited?: boolean = true;
  listenMessageHandler?: (
    msg: Api.Message,
    options?: { isEdited?: boolean }
  ) => Promise<void>;
  eventHandlers?: PluginEventHandler[];
  cronTasks?: Record<string, CronTask>;
  setup?(context: PluginRuntimeContext): Promise<void> | void;
  cleanup?(): Promise<void> | void;

  /** Optional: Panel settings adapter. If provided, auto-registers with Panel. */
  panelAdapter?: PanelSettingsAdapter;
}

function isValidPlugin(obj: unknown): obj is Plugin {
  if (!obj || typeof obj !== "object") return false;
  const candidate = obj as Partial<Plugin>;

  const desc = candidate.description;
  const isValidDescription =
    typeof desc === "string" || typeof desc === "function";

  if (!isValidDescription) return false;

  if (typeof candidate.cmdHandlers !== "object" || candidate.cmdHandlers === null) {
    return false;
  }
  for (const key of Object.keys(candidate.cmdHandlers)) {
    if (typeof candidate.cmdHandlers[key] !== "function") {
      return false;
    }
  }

  if (
    candidate.listenMessageHandler &&
    typeof candidate.listenMessageHandler !== "function"
  ) {
    return false;
  }

  if (candidate.cronTasks) {
    if (typeof candidate.cronTasks !== "object") return false;
    for (const key of Object.keys(candidate.cronTasks)) {
      const task = candidate.cronTasks[key];
      if (typeof task.cron !== "string") return false;
      if (typeof task.handler !== "function") return false;
    }
  }

  if (candidate.setup && typeof candidate.setup !== "function") {
    return false;
  }

  if (candidate.cleanup && typeof candidate.cleanup !== "function") {
    return false;
  }

  if (candidate.panelAdapter && typeof candidate.panelAdapter !== "object") {
    return false;
  }

  return true;
}

export { Plugin, isValidPlugin };
export type { PluginEventHandler, CronTask, PluginDescription };