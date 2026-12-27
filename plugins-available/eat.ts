// @musegram-plugin-version: 1.0.3
import * as path from "path";
import { Plugin, type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import sharp from "sharp";
import axios from "axios";
import { Api } from "teleproto";
import { CustomFile } from "teleproto/client/uploads";
import { getPrefixes } from "@utils/pluginManager";
import { safeGetReplyMessage } from "@utils/safeGetMessages";

const prefixes = getPrefixes();
const mainPrefix = prefixes[0];
const MAX_ASSET_CACHE_SIZE = 100;
const assetBufferCache = new Map<string, Buffer>();

function trimAssetCache(): void {
  if (assetBufferCache.size <= MAX_ASSET_CACHE_SIZE) return;
  const excess = assetBufferCache.size - MAX_ASSET_CACHE_SIZE;
  let count = 0;
  for (const key of Array.from(assetBufferCache.keys())) {
    if (count >= excess) break;
    assetBufferCache.delete(key);
    count++;
  }
}

interface RoleConfig {
  x: number;
  y: number;
  mask: string;
  brightness?: number;
  rotate?: number;
}

interface StampConfig {
  size?: number;
  scale?: number;
  rotate?: number;
  opacity?: number;
}

interface EntryConfig {
  name: string;
  url: string;
  me?: RoleConfig;
  you?: RoleConfig;
  stamp?: StampConfig;
}

interface EatConfig {
  [key: string]: EntryConfig;
}

let config: EatConfig = {};
let resourceBaseUrl = "";

let baseConfigURL =
  "https://raw.githubusercontent.com/MusegramOrg/Musegram-Plugins/refs/heads/main/eat/config.json";

function resolveResourceUrl(path: string): string {
  if (path.startsWith("http://") || path.startsWith("https://")) {
    // 远程配置里的绝对 URL 只允许 GitHub 资源域名，防止被指向内网/第三方
    const u = new URL(path);
    if (u.protocol !== "https:" || !["github.com", "raw.githubusercontent.com"].includes(u.hostname)) {
      throw new Error(`不允许的资源域名: ${u.hostname}`);
    }
    return path;
  }
  return `${resourceBaseUrl}/${path}`;
}

async function loadConfigResource(url: string, forceUpdate = false) {
  const parseAndSetConfig = (content: string) => {
    const fullConfig = JSON.parse(content);
    if (!fullConfig.resources) {
      throw new Error("配置文件格式错误，缺少resources 字段");
    }
    const regex =
      /^https:\/\/raw\.githubusercontent\.com\/([^\/]+)\/([^\/]+)\/refs\/heads\/([^\/]+)\/(.+)$/;
    const match = url.match(regex);
    if (!match) throw new Error("URL格式不正确");
    const [, repo_owner, repo_name, branch] = match;
    const base_url_template =
      "https://github.com/${repo_owner}/${repo_name}/raw/${branch}";
    if (!repo_owner || !repo_name || !branch) {
      throw new Error("URL格式不正确, 缺少 repo_owner, repo_name, branch等信息");
    }

    resourceBaseUrl = base_url_template
      .replace("${repo_owner}", repo_owner)
      .replace("${repo_name}", repo_name)
      .replace("${branch}", branch);

    config = fullConfig.resources;
    console.log(
      `配置加载成功，当前分支: ${branch}, 资源基础URL: ${resourceBaseUrl}`
    );
  };

  if (!forceUpdate && Object.keys(config || {}).length > 0) {
    return;
  }

  const response = await axios.get(url, { responseType: "arraybuffer", timeout: 15000, maxContentLength: 10 * 1024 * 1024 });
  const content = Buffer.from(response.data).toString("utf-8");
  parseAndSetConfig(content);
}

// 配置懒加载：首次命令/面板刷新时才拉取，import 无网络副作用

function formatStickerList(): string {
  return Object.keys(config)
    .sort((a, b) => a.localeCompare(b))
    .map((key) => `${key} - ${config[key].name}`)
    .join("\n");
}

async function sendStickerList(msg: Api.Message) {
  await msg.edit({
    text: `当前表情包：\n${formatStickerList()}`,
  });
}

function getRandomEntry(): EntryConfig {
  const values = Object.values(config);
  const randomIndex = Math.floor(Math.random() * values.length);
  return values[randomIndex];
}

async function getAssetBuffer(url: string): Promise<Buffer> {
  const absoluteUrl = resolveResourceUrl(url);
  const cached = assetBufferCache.get(absoluteUrl);
  if (cached) return cached;

  const response = await axios.get(absoluteUrl, {
    responseType: "arraybuffer",
    timeout: 15000,
    maxContentLength: 20 * 1024 * 1024,
  });
  const buf = Buffer.from(response.data);
  assetBufferCache.set(absoluteUrl, buf);
  trimAssetCache();
  return buf;
}

async function iconMaskedFor(params: {
  role: RoleConfig;
  avatar: Buffer;
}): Promise<sharp.OverlayOptions> {
  const { role, avatar } = params;

  const maskBuffer = await getAssetBuffer(role.mask);
  const { width: maskWidth, height: maskHeight } = await sharp(
    maskBuffer
  ).metadata();

  let iconRotate = await sharp(avatar).resize(maskWidth, maskHeight).toBuffer();

  if (role.rotate) {
    iconRotate = await sharp(iconRotate).rotate(role.rotate).toBuffer();
  }
  if (role.brightness) {
    iconRotate = await sharp(iconRotate)
      .modulate({ brightness: role.brightness })
      .toBuffer();
  }

  let iconSharp = sharp(iconRotate);

  const { width: iconWidth, height: iconHeight } = await iconSharp.metadata();

  const left = Math.max(0, Math.floor((iconWidth - maskWidth) / 2));
  const top = Math.max(0, Math.floor((iconHeight - maskHeight) / 2));

  let cropped = iconSharp.extract({
    left,
    top,
    width: maskWidth,
    height: maskHeight,
  });

  let iconMasked = await cropped
    .composite([
      {
        input: maskBuffer,
        blend: "dest-in",
      },
    ])
    .png()
    .toBuffer();

  return {
    input: iconMasked,
    top: role.y,
    left: role.x,
  };
}

async function downloadProfilePhoto(msg: Api.Message): Promise<Buffer | null> {
  const replied = await safeGetReplyMessage(msg);
  const fromId = replied?.senderId;
  if (!fromId) {
    await msg.edit({ text: "无法获取对方头像" });
    return null;
  }

  const buf = (await msg.client?.downloadProfilePhoto(fromId, {
    isBig: false,
  })) as Buffer | undefined;
  if (!buf) return null;
  return buf;
}

async function downloadMedia(msg: Api.Message): Promise<Buffer | null> {
  const replied = await safeGetReplyMessage(msg);
  if (!replied) {
    await msg.edit({ text: "请回复一条图片消息" });
    return null;
  }
  if (!replied.media) {
    await msg.edit({ text: "请回复一条图片消息" });
    return null;
  }
  const mimeType = (replied.media as any).document?.mimeType;
  const buf = (await msg.client?.downloadMedia(replied, {
    thumb: ["video/webm"].includes(mimeType) ? 0 : 1,
  })) as Buffer | undefined;
  if (!buf || buf.length > 20 * 1024 * 1024) return null;
  return buf;
}

async function downloadAvatar(
  msg: Api.Message,
  isEat2: Boolean
): Promise<Buffer | null> {
  return isEat2 ? await downloadMedia(msg) : await downloadProfilePhoto(msg);
}

async function compositeWithEntryConfig(parmas: {
  entry: EntryConfig;
  msg: Api.Message;
  isEat2: boolean;
  trigger?: Api.Message;
}): Promise<void> {
  const { entry, msg, isEat2, trigger } = parmas;

  const youAvatarBuffer = await downloadAvatar(msg, isEat2);
  if (!youAvatarBuffer) return;

  if (entry.stamp) {
    const stampCfg = entry.stamp || {};
    const size = stampCfg.size ?? 512;
    const scale = stampCfg.scale ?? 0.9;
    const rotate = stampCfg.rotate ?? -12;
    const opacity = stampCfg.opacity ?? 0.6;

    const stampBuf = await getAssetBuffer(entry.url);

    const base = await sharp(youAvatarBuffer)
      .resize(size, size, { fit: "cover" })
      .png()
      .toBuffer();

    const stampRotated = await sharp(stampBuf)
      .resize({ width: Math.round(size * scale) })
      .rotate(rotate, { background: { r: 0, g: 0, b: 0, alpha: 0 } })
      .ensureAlpha()
      .linear([1, 1, 1, opacity], [0, 0, 0, 0])
      .png()
      .toBuffer();

    const stampFinal = await sharp(stampRotated)
      .resize({ width: size, height: size, fit: "inside" })
      .png()
      .toBuffer();

    const outBuffer = await sharp(base)
      .composite([{ input: stampFinal, gravity: "center" }])
      .webp({ lossless: true })
      .toBuffer();

    const file = new CustomFile("output.webp", outBuffer.length, "", outBuffer);
    const { width = size, height = size } = await sharp(outBuffer).metadata();

    const stickerAttr = new Api.DocumentAttributeSticker({
      alt: entry.name,
      stickerset: new Api.InputStickerSetEmpty(),
    });

    const imageSizeAttr = new Api.DocumentAttributeImageSize({
      w: width,
      h: height,
    });

    const filenameAttr = new Api.DocumentAttributeFilename({
      fileName: "output.webp",
    });

    await msg.client?.sendFile(msg.peerId, {
      file,
      forceDocument: false,
      attributes: [stickerAttr, imageSizeAttr, filenameAttr],
      replyTo: await safeGetReplyMessage(msg),
    });
    return;
  }

  const baseBuffer = await getAssetBuffer(entry.url);

  let composite: sharp.OverlayOptions[] = [];
  if (entry.you) {
    const iconMasked = await iconMaskedFor({
      role: entry.you,
      avatar: youAvatarBuffer,
    });
    composite.push(iconMasked);
  }

  if (entry.me) {
    const meId = trigger?.fromId || msg.fromId;
    if (!meId) {
      await msg.edit({ text: "无法获取自己的头像" });
      return;
    }
    const meAvatarBuffer = (await msg.client?.downloadProfilePhoto(meId, {
      isBig: false,
    })) as Buffer | undefined;
    if (!meAvatarBuffer) {
      await msg.edit({ text: "无法获取自己的头像" });
      return;
    }
    const iconMasked = await iconMaskedFor({
      role: entry.me,
      avatar: meAvatarBuffer,
    });
    composite.push(iconMasked);
  }

  const outBuffer = await sharp(baseBuffer)
    .composite(composite)
    .webp({ quality: 100 })
    .toBuffer();

  const file = new CustomFile("output.webp", outBuffer.length, "", outBuffer);
  const { width = 512, height = 512 } = await sharp(outBuffer).metadata();

  const stickerAttr = new Api.DocumentAttributeSticker({
    alt: entry.name,
    stickerset: new Api.InputStickerSetEmpty(),
  });

  const imageSizeAttr = new Api.DocumentAttributeImageSize({
    w: width,
    h: height,
  });

  const filenameAttr = new Api.DocumentAttributeFilename({
    fileName: "output.webp",
  });

  await msg.client?.sendFile(msg.peerId, {
    file,
    forceDocument: false,
    attributes: [stickerAttr, imageSizeAttr, filenameAttr],
    replyTo: await safeGetReplyMessage(msg),
  });
}

async function sendSticker(params: {
  entry: EntryConfig;
  msg: Api.Message;
  trigger?: Api.Message;
  isEat2: boolean;
}) {
  const { entry, msg, trigger, isEat2 } = params;
  const cmd = msg.message.slice(1).split(" ")[0];
  await msg.edit({ text: `正在生成 ${entry.name} 表情包···` });
  await compositeWithEntryConfig({ entry, msg, isEat2, trigger });
  await msg.delete();
}

async function ensureConfigLoaded(msg?: Api.Message): Promise<void> {
  if (!config || Object.keys(config).length === 0) {
    if (msg) {
      await msg.edit({ text: "正在加载表情包配置..." });
    }
    await loadConfigResource(baseConfigURL);
  }
}

async function handleSetCommand(params: {
  msg: Api.Message;
  url: string;
}): Promise<void> {
  const { msg, url } = params;
  await msg.edit({
    text: "强制更新表情包配置中，请稍等...",
  });
  await loadConfigResource(url, true);
  await msg.edit({
    text: `✅ 已强制更新表情包配置\n当前表情包：\n${formatStickerList()}`,
  });
}

const fn = async (
  msg: Api.Message,
  trigger?: Api.Message,
  isEat2: boolean = false
) => {
  const [, ...args] = msg.message.split(" ");

  if (!msg.isReply) {
    if (args[0] == "set") {
      let url = args[1] || baseConfigURL;
      await handleSetCommand({ msg, url });
      return;
    }

    await ensureConfigLoaded(msg);
    await sendStickerList(msg);
    return;
  }

  await ensureConfigLoaded(msg);

  if (args.length == 0) {
    const entry = getRandomEntry();
    await sendSticker({ entry, msg, trigger, isEat2 });
  } else {
    const stickerName = args[0];
    const entrys = Object.keys(config);
    if (!entrys.includes(stickerName)) {
      await msg.edit({
        text: `找不到 ${stickerName} 该表情包，目前可用表情包如下:\n${formatStickerList()}`,
      });
      return;
    }
    let entry = config[stickerName];
    await sendSticker({ entry, msg, trigger, isEat2 });
  }
};

const help_text =
  `表情包插件，智能缓存机制，首次使用自动下载配置\n` +
  `• <code>${mainPrefix}eat</code> - 获取表情包列表（优先使用缓存）\n` +
  `• <code>${mainPrefix}eat set [url]</code> - 强制更新配置（覆盖缓存；url 仅限 GitHub/raw.githubusercontent.com）\n` +
  `• 回复消息 + <code>${mainPrefix}eat &lt;名称&gt;</code> - 用对方头像生成指定表情包\n` +
  `• 回复消息 + <code>${mainPrefix}eat</code> - 随机生成表情包\n` +
  `• <code>${mainPrefix}eat2</code> 同 eat，但用被回复消息中的图片代替对方头像（回复图片消息使用）\n\n` +
  `若想实现定时更新表情包配置, 可安装并使用 <code>${mainPrefix}tpm i acron</code>  
每天2点自动更新 <code>eat</code> 的表情包配置(调用 <code>${mainPrefix}eat set</code> 命令)  

<pre>${mainPrefix}acron cmd 0 0 2 * * * me 定时更新表情包  
${mainPrefix}eat set</pre>  
`;

class EatPlugin extends Plugin {

  description: string = `${help_text}`;

  private panelResult = "";

  panelAdapter: PanelSettingsAdapter = {
    id: "eat",
    title: "eat 头像表情包",
    description: "配置状态与刷新；生成仍回复消息用 eat/eat2，set 命令保留兼容。",
    category: "插件配置",
    icon: "🍽️",
    getSchema: (): PanelSettingField[] => [
      { key: "status", label: "表情配置", type: "status" },
      { key: "source", label: "配置来源", type: "status" },
      { key: "refresh", label: "刷新配置", type: "action", actionLabel: "刷新",
        description: "重新拉取默认配置（与 eat set 同一内存配置）" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => ({
      status: Object.keys(config).length ? `已加载 ${Object.keys(config).length} 个表情` : "未加载（首次使用时拉取）",
      source: baseConfigURL,
      __action_result: this.panelResult,
      __reload_schema: true,
    }),
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      if (patch.__action === "refresh") {
        await loadConfigResource(baseConfigURL, true);
        this.panelResult = `✅ 已刷新，共 ${Object.keys(config).length} 个表情`;
      }
    },
  };

  cleanup(): void {
    assetBufferCache.clear();
  }

  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    eat: async (msg, trigger?: Api.Message) => {
      await fn(msg, trigger);
    },
    eat2: async (msg: Api.Message, trigger?: Api.Message) => {
      await fn(msg, trigger, true);
    },
  };

}

export default new EatPlugin();

