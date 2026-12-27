// @musegram-plugin-version: 1.0.3
import { Plugin, type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import sharp from "sharp";
import axios from "axios";
import {
  createDirectoryInAssets,
  createDirectoryInTemp,
} from "@utils/pathHelpers";
import { getPrefixes } from "@utils/pluginManager";
import path from "path";
import fs from "fs";
import { Api, utils } from "teleproto";
import type { EntityLike } from "teleproto/define";
import bigInteger from "big-integer";
import { encode, UnencodedFrame } from "modern-gif";
import { execFile } from "child_process";
import { promisify } from "util";
import { safeGetReplyMessage } from "@utils/safeGetMessages";

import { htmlEscape } from "@utils/htmlEscape";

const execFileAsync = promisify(execFile);

// 由于gif可能很多帧，最好缓存在本地，而不是每次都远程拿不同的帧数
const ASSET_PATH = createDirectoryInAssets("eatgif");
// 用来保存缓存的gif资源以及webm资源
const TEMP_PATH = createDirectoryInTemp("eatgif");

interface RoleConfig {
  x: number;
  y: number;
  mask: string;
  rotate?: number;
  brightness?: number;
}

interface GifResConfig {
  url: string;
  delay?: number;
  me?: RoleConfig;
  you?: RoleConfig;
}

// 表情包详细配置
interface EatGifConfig {
  width: number;
  height: number;
  res: GifResConfig[];
}

// 各种表情包配置列表
interface EatGifListConfig {
  [key: string]: { url: string; desc: string };
}

// 测试时可以更换主体url
const baseRepoURL =
  "https://github.com/MusegramOrg/Musegram-Plugins/raw/refs/heads/main/eatgif/";
const baseConfigURL = baseRepoURL + "config.json";

let config: EatGifListConfig;

// 还是每次生命周期仅加载一次资源，或者 clear 来重载
async function loadGifListConfig(url: string): Promise<void> {
  const res = await axios.get(url, { timeout: 15000, maxContentLength: 2 * 1024 * 1024 });
  config = res.data;
}
// 配置懒加载：首次命令/面板刷新时才拉取，import 无网络副作用

// 命令前缀与帮助
const prefixes = getPrefixes();
const mainPrefix = prefixes[0];
const pluginName = "eatgif";
const commandName = `${mainPrefix}${pluginName}`;

const help_text = `🧩 <b>头像动图表情</b>

<b>用法：</b>
<code>${commandName} [list|clear|名称]</code>
• <b>空 / list</b>：查看表情列表
• <b>clear</b>：清理缓存并刷新配置
• <b>生成</b>：回复目标消息并输入名称（用自己与对方头像融合）`;

async function ensureConfig(): Promise<void> {
  if (!config) await loadGifListConfig(baseConfigURL);
}

async function loadGifDetailConfig(url: string): Promise<EatGifConfig> {
  if (/^https?:\/\//i.test(url) || url.includes("..")) throw new Error("不允许的配置路径");
  const res = await axios.get(baseRepoURL + url, { timeout: 15000, maxContentLength: 2 * 1024 * 1024 });
  return res.data;
}

/**
 * 头像始终是小文件，直接通过其所属 DC 请求单个 upload.GetFile chunk。
 * 避免 teleproto downloadProfilePhoto 进入 MediaScheduler 的 5 × 15 秒重试链。
 */
export async function downloadAvatarDirect(
  client: NonNullable<Api.Message["client"]>,
  entityLike: EntityLike,
): Promise<Buffer | undefined> {
  const entity = entityLike instanceof Api.User ||
    entityLike instanceof Api.Chat ||
    entityLike instanceof Api.Channel
    ? entityLike
    : await client.getEntity(entityLike);
  if (!("photo" in entity)) return undefined;
  const photo = entity.photo;
  if (
    !photo ||
    photo instanceof Api.UserProfilePhotoEmpty ||
    photo instanceof Api.ChatPhotoEmpty
  ) {
    return undefined;
  }

  const result = await client.invoke(
    new Api.upload.GetFile({
      location: new Api.InputPeerPhotoFileLocation({
        peer: utils.getInputPeer(entity),
        photoId: photo.photoId,
        big: false,
      }),
      offset: bigInteger.zero,
      limit: 512 * 1024,
      precise: true,
    }),
    photo.dcId,
  );

  if (!(result instanceof Api.upload.File)) return undefined;
  return Buffer.isBuffer(result.bytes) && result.bytes.length > 0
    ? result.bytes
    : undefined;
}

// 由于很多帧，每个帧又有不同的mask等配置，最好就是缓存
async function assetBufferFor(filePath: string): Promise<Buffer> {
  if (/^https?:\/\//i.test(filePath)) throw new Error("不允许的资源路径");
  const localPath = path.resolve(ASSET_PATH, filePath);
  if (!localPath.startsWith(path.resolve(ASSET_PATH) + path.sep)) throw new Error("资源路径越界");
  const url = baseRepoURL + filePath;
  if (fs.existsSync(localPath)) {
    const buffer: Buffer = fs.readFileSync(localPath);
    if (buffer.length > 20 * 1024 * 1024) throw new Error("资源文件过大");
    return buffer;
  }
  const res = await axios.get(url, { responseType: "arraybuffer", timeout: 30000, maxContentLength: 20 * 1024 * 1024 });
  fs.mkdirSync(path.dirname(localPath), { recursive: true });
  fs.writeFileSync(localPath, res.data);
  return res.data;
}

class EatGifPlugin extends Plugin {

  description: string = `生成头像融合动图\n\n${help_text}`;

  private busy = false;
  private panelResult = "";

  panelAdapter: PanelSettingsAdapter = {
    id: "eatgif",
    title: "eatgif 头像动图表情",
    description: "配置状态与清缓存；生成仍回复消息用命令，clear 命令保留兼容。",
    category: "插件配置",
    icon: "🧩",
    getSchema: (): PanelSettingField[] => [
      { key: "status", label: "表情配置", type: "status" },
      { key: "cache", label: "本地缓存", type: "status" },
      { key: "clear", label: "清缓存并刷新配置", type: "action", actionLabel: "清理", actionDanger: true,
        description: "删除 assets/eatgif 缓存并重新拉取配置；生成中不可用" },
    ],
    getValues: async (): Promise<Record<string, unknown>> => ({
      status: config ? `已加载 ${Object.keys(config).length} 个表情` : "未加载（首次使用时拉取）",
      cache: fs.existsSync(ASSET_PATH) ? "有缓存" : "无缓存",
      __action_result: this.panelResult,
      __reload_schema: true,
    }),
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      if (patch.__action === "clear") {
        if (this.busy) throw new Error("正在生成中，等它完成再清缓存");
        this.busy = true;
        try {
          fs.rmSync(ASSET_PATH, { recursive: true, force: true });
          await loadGifListConfig(baseConfigURL);
          this.panelResult = "✅ 已清理缓存并刷新配置";
        } finally {
          this.busy = false;
        }
      }
    },
  };
  cmdHandlers: Record<
    string,
    (msg: Api.Message, trigger?: Api.Message) => Promise<void>
  > = {
    eatgif: async (msg, trigger) => {
      await this.handleEatGif(msg, trigger);
    },
  };

  private async handleEatGif(msg: Api.Message, trigger?: Api.Message) {
    const firstLine = (msg.message || msg.text || "").split(/\r?\n/g)[0] || "";
    const parts = firstLine.trim().split(/\s+/) || [];
    const [, ...args] = parts;
    const sub = (args[0] || "").toLowerCase();

    try {
      await ensureConfig();

      if (!sub || sub === "list") {
        await msg.edit({ text: this.listAllStickers(), parseMode: "html" });
        return;
      }

      if (sub === "help") {
        await msg.edit({ text: help_text, parseMode: "html" });
        return;
      }

      if (sub === "clear") {
        if (this.busy) {
          await msg.edit({ text: "⏳ 正在生成中，等它完成再清缓存", parseMode: "html" });
          return;
        }
        this.busy = true;
        try {
          await this.clearRes(msg);
        } finally {
          this.busy = false;
        }
        return;
      }

      if (!Object.keys(config).includes(sub)) {
        const text = `❌ 未找到 <code>${htmlEscape(
          sub
        )}</code>\n\n${this.listAllStickers()}`;
        await msg.edit({ text, parseMode: "html" });
        return;
      }

      if (!msg.isReply && !trigger?.isReply) {
        await msg.edit({
          text: `💡 请先回复一个用户的消息再执行\n\n使用：<code>${commandName} list</code> 查看表情列表`,
          parseMode: "html",
        });
        return;
      }

      if (this.busy) {
        await msg.edit({ text: "⏳ 已有生成/清缓存任务在进行中，等它完成再发下一条", parseMode: "html" });
        return;
      }
      this.busy = true;
      try {
        await msg.edit({
          text: `⏳ 正在生成 <b>${htmlEscape(config[sub].desc)}</b>...`,
          parseMode: "html",
        });
        await this.generateGif(sub, { msg, trigger });
      } finally {
        this.busy = false;
      }
    } catch (e: any) {
      await msg.edit({
        text: `❌ 失败：${htmlEscape(e?.message || String(e))}`,
        parseMode: "html",
      });
    }
  }

  private listAllStickers(): string {
    const keys = Object.keys(config || {});
    const items = keys.map(
      (k) => `• <code>${htmlEscape(k)}</code> - ${htmlEscape(config[k].desc)}`
    );
    const header = `🧩 <b>可用表情列表</b>\n使用：<code>${commandName} &lt;名称&gt;</code>（需回复Ta）\n\n`;
    return header + items.join("\n");
  }

  private async clearRes(msg: Api.Message): Promise<void> {
    fs.rmSync(ASSET_PATH, { recursive: true, force: true });
    await loadGifListConfig(baseConfigURL);
    await msg.edit({ text: "🧹 已清理缓存并刷新配置", parseMode: "html" });
  }

  private async generateGif(
    gifName: string,
    params: { msg: Api.Message; trigger?: Api.Message }
  ) {
    const { msg, trigger } = params;
    const gifConfig = await loadGifDetailConfig(config[gifName].url);
    if (!Array.isArray(gifConfig.res) || gifConfig.res.length === 0 || gifConfig.res.length > 200) throw new Error("动图帧数异常");
    if (!(gifConfig.width > 0 && gifConfig.width <= 1024 && gifConfig.height > 0 && gifConfig.height <= 1024)) throw new Error("动图尺寸异常");

    // 由于要生成很多张图片，最好就是保存 self.avatar 以及 you.avatar 不断调用
    const meAvatarBuffer = await this.getSelfAvatarBuffer(msg, trigger);
    if (!meAvatarBuffer) {
      await msg.edit({ text: "无法获取自己的头像" });
      await msg.deleteWithDelay(2000);
      return;
    }
    const youAvatarBuffer = await this.getYouAvatarBuffer(msg, trigger);
    if (!youAvatarBuffer) {
      await msg.edit({ text: "无法获取对方的头像" });
      await msg.deleteWithDelay(2000);
      return;
    }
    let tasks = [];
    for (let i = 0; i < gifConfig.res.length; i++) {
      const entry = gifConfig.res[i];
      tasks.push(
        this.compositeWithEntryConfig(entry, {
          youAvatarBuffer,
          meAvatarBuffer,
        })
      );
    }
    const result = await Promise.all(tasks);

    if (result.length === 0 || result.every((r) => !r)) {
      await msg.edit({ text: "合成动图失败" });
      return;
    }

    let frames: UnencodedFrame[] = [];
    for (let i = 0; i < gifConfig.res.length; i++) {
      const buffer = result[i];
      if (!buffer) continue;
      const data = Buffer.from(buffer);
      const delay = gifConfig.res[i].delay;
      frames.push({
        data,
        delay: delay ? delay : 100,
      });
    }

    const output = await encode({
      width: gifConfig.width,
      height: gifConfig.height,
      frames,
    });

    const stamp = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    const gifPath = path.join(TEMP_PATH, `output-${stamp}.gif`);
    const webmPath = path.join(TEMP_PATH, `output-${stamp}.webm`);

    fs.writeFileSync(gifPath, Buffer.from(output));

    try {
      await msg.edit({ text: "⏳ 正在转换为 webm 格式..." });
      await execFileAsync('ffmpeg', ['-y', '-i', gifPath, '-c:v', 'libvpx-vp9', '-b:v', '0', '-crf', '41', '-pix_fmt', 'yuva420p', '-auto-alt-ref', '0', webmPath], { timeout: 120000 });
      await msg.client?.sendFile(msg.peerId, {
        file: webmPath,
        attributes: [
          new Api.DocumentAttributeSticker({
            alt: "✨",
            stickerset: new Api.InputStickerSetEmpty(),
          }),
        ],
        replyTo: await safeGetReplyMessage(msg),
      });
    } catch (e) {
      console.log("exec ffmpeg error", e);
      await msg.edit({ text: `生成 webm 失败 ${e}` });
      await msg.client?.sendFile(msg.peerId, {
        file: gifPath,
        replyTo: await safeGetReplyMessage(msg),
      });
    }

    await msg.delete();

    fs.rmSync(gifPath, { force: true, recursive: true });
    fs.rmSync(webmPath, { force: true, recursive: true });
  }

  // 合成每一帧
  private async compositeWithEntryConfig(
    entry: GifResConfig,
    parmas: {
      youAvatarBuffer: Buffer;
      meAvatarBuffer: Buffer;
    }
  ): Promise<Buffer | undefined> {
    const { youAvatarBuffer, meAvatarBuffer } = parmas;

    const mainCanvas = await assetBufferFor(entry.url);

    let composite: sharp.OverlayOptions[] = [];
    if (entry.you) {
      const iconMasked = await this.iconMaskedFor(entry.you, youAvatarBuffer);
      composite.push(iconMasked);
    }

    // 如果有两人互动
    if (entry.me) {
      const iconMasked = await this.iconMaskedFor(entry.me, meAvatarBuffer);
      composite.push(iconMasked);
    }

    const outBuffer = await sharp(mainCanvas)
      .composite(composite)
      .raw()
      .toBuffer();

    return outBuffer;
  }

  // 拿到每一帧头像位置及裁剪形状
  private async iconMaskedFor(
    role: RoleConfig,
    avatar: Buffer
  ): Promise<sharp.OverlayOptions> {
    const maskBuffer = await assetBufferFor(role.mask);
    const { width: maskWidth, height: maskHeight } = await sharp(
      maskBuffer
    ).metadata();

    let iconRotate = await sharp(avatar)
      .resize(maskWidth, maskHeight)
      .toBuffer();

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
          blend: "dest-in", // 保留 mask 区域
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

  // 获取头像等数据
  private async getSelfAvatarBuffer(
    msg: Api.Message,
    trigger?: Api.Message
  ): Promise<Buffer | undefined> {
    const meId = trigger?.fromId || msg.fromId;
    if (!meId) {
      return;
    }
    const client = msg.client;
    if (!client) return;
    const meEntity = trigger?.sender ?? msg.sender ?? meId;
    return downloadAvatarDirect(client, meEntity);
  }

  private async getYouAvatarBuffer(
    msg: Api.Message,
    trigger?: Api.Message
  ): Promise<Buffer | undefined> {
    let replyTo = await safeGetReplyMessage(msg);
    if (!replyTo) {
      replyTo = await safeGetReplyMessage(trigger);
    }
    if (!replyTo?.senderId) return;
    const client = msg.client;
    if (!client) return;
    return downloadAvatarDirect(client, replyTo.sender ?? replyTo.senderId);
  }

}

export default new EatGifPlugin();
