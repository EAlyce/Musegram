/**
 * Musegram Panel — plugin settings registry (hooks for any plugin).
 *
 * Plugins (or built-in adapters) call:
 *   import { registerPanelSettings } from "@utils/panel";
 *   registerPanelSettings({ id, title, getSchema, getValues, setValues });
 *
 * Built-in providers cover core system plugins without modifying them.
 */

import { logger } from "@utils/logger";
import type { PanelSettingField, PanelSettingsProvider } from "./types";
import { getPluginPanelAdapters } from "@utils/pluginManager";

const providers = new Map<string, PanelSettingsProvider>();
const pluginAdapterIds = new Set<string>();

export function registerPanelSettings(provider: PanelSettingsProvider): void {
  if (!provider?.id || typeof provider.id !== "string") {
    throw new Error("panel settings provider requires a string id");
  }
  if (typeof provider.getSchema !== "function" || typeof provider.getValues !== "function" || typeof provider.setValues !== "function") {
    throw new Error(`panel settings provider "${provider.id}" missing getSchema/getValues/setValues`);
  }
  const isNew = !providers.has(provider.id);
  providers.set(provider.id, provider);
  if (isNew) logger.info(`[panel] settings provider registered: ${provider.id}`);
}

export function unregisterPanelSettings(id: string): void {
  if (providers.delete(id)) {
    logger.info(`[panel] settings provider removed: ${id}`);
  }
}

export function listPanelSettingsProviders(): PanelSettingsProvider[] {
  return Array.from(providers.values()).sort((a, b) =>
    a.title.localeCompare(b.title, "zh-CN"),
  );
}

export function getPanelSettingsProvider(
  id: string,
): PanelSettingsProvider | undefined {
  return providers.get(id);
}

export async function getProviderSnapshot(id: string): Promise<{
  id: string;
  title: string;
  description?: string;
  category?: string;
  icon?: string;
  schema: PanelSettingField[];
  values: Record<string, unknown>;
}> {
  const p = providers.get(id);
  if (!p) throw new Error(`未找到设置提供者: ${id}`);
  const [schema, values] = await Promise.all([
    Promise.resolve(p.getSchema()),
    Promise.resolve(p.getValues()),
  ]);
  // Redact secret fields in values for UI list (still editable via set).
  const safeValues: Record<string, unknown> = { ...values };
  for (const field of schema) {
    if (field.secret && safeValues[field.key] != null && safeValues[field.key] !== "") {
      safeValues[field.key] = "••••••••";
    }
  }
  return {
    id: p.id,
    title: p.title,
    description: p.description,
    category: p.category,
    icon: p.icon,
    schema,
    values: safeValues,
  };
}

export async function applyProviderValues(
  id: string,
  patch: Record<string, unknown>,
): Promise<Record<string, unknown>> {
  const p = providers.get(id);
  if (!p) throw new Error(`未找到设置提供者: ${id}`);
  if (!patch || typeof patch !== "object") {
    throw new Error("patch 必须是对象");
  }
  // Don't write redacted placeholders back.
  const clean: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(patch)) {
    if (v === "••••••••") continue;
    clean[k] = v;
  }
  // Bound every fillable field server-side: reasonable defaults, no overflow.
  const schema = await Promise.resolve(p.getSchema()).catch(() => [] as PanelSettingField[]);
  for (const f of schema) {
    if (!(f.key in clean)) continue;
    const v = clean[f.key];
    if (f.type === "number") {
      const min = f.min ?? -1_000_000_000;
      const max = f.max ?? 1_000_000_000;
      let n = typeof v === "number" ? v : Number(v);
      if (!Number.isFinite(n)) n = typeof f.default === "number" ? f.default : min;
      n = Math.min(max, Math.max(min, n));
      if (Number.isInteger(min) && Number.isInteger(max) && (f.step == null || Number.isInteger(f.step))) {
        n = Math.round(n);
      }
      clean[f.key] = n;
    } else if (f.type === "boolean") {
      clean[f.key] = v === true || v === "true" || v === 1;
    } else if (f.type === "select" && f.options?.length) {
      if (!f.options.some((o) => o.value === String(v))) {
        clean[f.key] = typeof f.default === "string" ? f.default : f.options[0].value;
      }
    } else if (typeof v === "string") {
      const cap = f.maxLength ?? (f.type === "textarea" || f.type === "provider-list" ? 20000 : 2000);
      clean[f.key] = v.slice(0, cap);
    }
  }
  await p.setValues(clean);
  const snap = await getProviderSnapshot(id);
  return snap.values;
}

export function clearPanelSettingsProviders(): void {
  providers.clear();
}

/** Auto-register all plugin panel adapters (called from controller on startup) */
export function registerPluginPanelAdapters(): void {
  const adapters = getPluginPanelAdapters();
  for (const adapter of adapters) {
    // Wrap adapter into PanelSettingsProvider format
    const provider: PanelSettingsProvider = {
      id: adapter.id,
      title: adapter.title,
      description: adapter.description,
      category: adapter.category || "插件配置",
      icon: adapter.icon || "⚙️",
      getSchema: adapter.getSchema.bind(adapter),
      getValues: adapter.getValues.bind(adapter),
      setValues: adapter.setValues.bind(adapter),
    };
    registerPanelSettings(provider);
    pluginAdapterIds.add(adapter.id);
  }
}

export function unregisterPluginPanelAdapters(): void {
  const adapters = getPluginPanelAdapters();
  for (const adapter of adapters) {
    unregisterPanelSettings(adapter.id);
  }
}

/** Diff-sync plugin panel adapters after incremental load/unload or reload. */
export function syncPluginPanelAdapters(): void {
  const adapters = getPluginPanelAdapters();
  const current = new Set(adapters.map((a) => a.id));
  for (const id of [...pluginAdapterIds]) {
    if (!current.has(id)) {
      unregisterPanelSettings(id);
      pluginAdapterIds.delete(id);
    }
  }
  for (const adapter of adapters) {
    registerPanelSettings({
      id: adapter.id,
      title: adapter.title,
      description: adapter.description,
      category: adapter.category || "插件配置",
      icon: adapter.icon || "⚙️",
      getSchema: adapter.getSchema.bind(adapter),
      getValues: adapter.getValues.bind(adapter),
      setValues: adapter.setValues.bind(adapter),
    });
    pluginAdapterIds.add(adapter.id);
  }
}
