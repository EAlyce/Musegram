// @musegram-plugin-version: 1.0.3
import { Plugin , type PanelSettingsAdapter, type PanelSettingField } from "@utils/pluginBase";
import { getGlobalClient } from "@utils/runtimeManager";
import { getPrefixes } from "@utils/pluginManager";
import { createDirectoryInAssets, createDirectoryInTemp } from "@utils/pathHelpers";
import { Api } from "teleproto";
import sharp from "sharp";
import * as fs from "fs";
import * as path from "path";
import { openStore as JSONFilePreset } from "@utils/lowdbStore";
import { sleep } from "teleproto/Helpers";
import { safeGetMessages } from "@utils/safeGetMessages";

import { htmlEscape } from "@utils/htmlEscape";

// 必需工具函数
// 获取命令前缀
const prefixes = getPrefixes();
const mainPrefix = prefixes[0];

// 配置接口
interface PicToStickerConfig {
  defaultEmoji: string;
  quality: number;
  format: 'webp' | 'png';
  size: number;
  background: string;
  autoDelete: boolean;
  compressionLevel: number;
}

class PicToStickerPlugin extends Plugin {

  private help_text = `🖼️ <b>pic_to_sticker - 图片转贴纸</b>

把 Telegram 图片消息转成方形贴纸发送（等比缩放后以背景补边）。命令 <code>${mainPrefix}pic_to_sticker</code> 与 <code>${mainPrefix}pts</code> 等价。

<b>🔧 使用：</b>
• 回复图片后 <code>${mainPrefix}pts</code> - 用默认表情转换
• 回复图片后 <code>${mainPrefix}pts [表情]</code> - 指定贴纸关联表情
• 回复相册（多图）中任意一张后 <code>${mainPrefix}pts batch</code> - 批量转换相册图片（最多 10 张，用默认表情）；回复单图则只转该图
• <code>${mainPrefix}pts config</code> - 查看当前配置
• <code>${mainPrefix}pts help</code>（或 <code>h</code>）- 显示本帮助

<b>⚙️ 配置（命令与面板等价，写同一配置）：</b>
• <code>${mainPrefix}pts config emoji [表情]</code> - 默认表情（默认 🙂）
• <code>${mainPrefix}pts config size [256-512]</code> - 贴纸边长像素（默认 512）
• <code>${mainPrefix}pts config quality [1-100]</code> - WebP 质量（默认 90）
• <code>${mainPrefix}pts config bg [transparent/white/black]</code> - 补边背景（默认 transparent，<code>background</code> 为别名）
• <code>${mainPrefix}pts config auto [on/off]</code> - 转换后自动删除命令消息（默认 on；不删除原图）
• <code>${mainPrefix}pts config format [webp/png]</code> - 输出格式（默认 webp）
• <code>${mainPrefix}pts config compression [0-9]</code> - 压缩级别（默认 6；PNG 为 compressionLevel，WebP 为 effort）

<b>📌 注意事项：</b>
• 只处理图片消息（相册/压缩图），以文件形式发送的 JPG/PNG/GIF 不处理；图片上限 20MB
• 输出默认 WebP，命令或面板均可改 PNG 及压缩级别；透明背景在 bg 为 transparent 时保留`;

  description = this.help_text;
  private configPath: string;
  private config: PicToStickerConfig;
  private tempDir: string;
  private assetsDir: string;
  
  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    "pic_to_sticker": this.handlePicToSticker.bind(this),
    "pts": this.handlePicToSticker.bind(this),
  };

  constructor() {
    super();
    this.assetsDir = createDirectoryInAssets("pic_to_sticker");
    this.tempDir = createDirectoryInTemp("pic_to_sticker");
    this.configPath = path.join(this.assetsDir, "config.json");
    this.config = {
      defaultEmoji: "🙂",
      quality: 90,
      format: 'webp',
      size: 512,
      background: 'transparent',
      autoDelete: false,
      compressionLevel: 6
    };
    this.loadConfig();
  }

  async setup(): Promise<void> {
    await this.loadConfig();
  }

  // Clamp every field: config may come from the panel or a hand-edited file,
  // and out-of-range values (huge size, unknown background) break sharp.
  private sanitizeConfig(raw: Partial<PicToStickerConfig>): PicToStickerConfig {
    const clamp = (v: unknown, min: number, max: number, def: number) => {
      const n = Number(v);
      return Number.isFinite(n) ? Math.min(max, Math.max(min, Math.round(n))) : def;
    };
    return {
      defaultEmoji: typeof raw.defaultEmoji === "string" && raw.defaultEmoji.trim()
        ? raw.defaultEmoji.trim().slice(0, 16) : "🙂",
      quality: clamp(raw.quality, 1, 100, 90),
      format: raw.format === "png" ? "png" : "webp",
      size: clamp(raw.size, 256, 512, 512),
      background: ["transparent", "white", "black"].includes(raw.background as string)
        ? (raw.background as string) : "transparent",
      // New installs default off (auto side effect); an explicit saved
      // true/false is preserved as-is.
      autoDelete: raw.autoDelete === true,
      compressionLevel: clamp(raw.compressionLevel, 0, 9, 6),
    };
  }

  private async loadConfig() {
    try {
      const db = await JSONFilePreset<PicToStickerConfig>(this.configPath, this.config);
      this.config = this.sanitizeConfig(db.data || {});
    } catch (error) {
      console.error("[pic_to_sticker] 加载配置失败:", error);
    }
  }

  private async saveConfig() {
    try {
      const db = await JSONFilePreset<PicToStickerConfig>(this.configPath, this.config);
      db.data = this.config;
      await db.write();
    } catch (error) {
      console.error("[pic_to_sticker] 保存配置失败:", error);
    }
  }

  private async handlePicToSticker(msg: Api.Message): Promise<void> {
    const client = await getGlobalClient();
    
    if (!client) {
      await msg.edit({
        text: "❌ 客户端未初始化",
        parseMode: "html"
      });
      return;
    }

    // acron.ts 模式参数解析
    const lines = msg.text?.trim()?.split(/\r?\n/g) || [];
    const parts = lines?.[0]?.split(/\s+/) || [];
    const [, ...args] = parts;
    const sub = (args[0] || "").toLowerCase();

    try {
      // 处理帮助命令
      if (sub === "help" || sub === "h") {
        await msg.edit({ text: this.help_text, parseMode: "html" });
        return;
      }

      // 处理配置命令
      if (sub === "config") {
        await this.handleConfig(msg, args.slice(1));
        return;
      }

      // 处理批量转换
      if (sub === "batch") {
        await this.handleBatchConvert(msg);
        return;
      }

      // 获取自定义表情（如果提供）
      const customEmoji = args[0] && !['help', 'h', 'config', 'batch'].includes(sub) ? args[0].slice(0, 16) : this.config.defaultEmoji;

      // 处理单张图片转换
      await this.convertSingleImage(msg, customEmoji);
    } catch (error: any) {
      console.error("[pic_to_sticker] 插件执行失败:", error);
      await msg.edit({
        text: `❌ <b>转换失败:</b> ${htmlEscape(error.message || '未知错误')}`,
        parseMode: "html"
      });
    }
  }

  private async handleConfig(msg: Api.Message, args: string[]): Promise<void> {
    const option = (args[0] || "").toLowerCase();
    const value = args[1] || "";

    try {
      // 显示当前配置
      if (!option) {
        const configDisplay = `⚙️ <b>当前配置</b>

` +
          `<b>默认表情:</b> ${htmlEscape(this.config.defaultEmoji)}
` +
          `<b>贴纸尺寸:</b> ${this.config.size}x${this.config.size}
` +
          `<b>图片质量:</b> ${this.config.quality}%
` +
          `<b>背景颜色:</b> ${this.config.background}
` +
          `<b>自动删除:</b> ${this.config.autoDelete ? '开启' : '关闭'}
` +
          `<b>输出格式:</b> ${this.config.format}\n` +
          `<b>压缩等级:</b> ${this.config.compressionLevel}

` +
          `💡 使用 <code>${mainPrefix}pts config [选项] [值]</code> 修改配置`;
        
        await msg.edit({ text: configDisplay, parseMode: "html" });
        return;
      }

      // 修改配置
      let updated = false;
      let message = "";

      switch (option) {
        case "emoji":
          if (!value) {
            message = `❌ 请提供表情，例如: <code>${mainPrefix}pts config emoji 🔥</code>`;
          } else {
            this.config.defaultEmoji = value.slice(0, 16);
            updated = true;
            message = `✅ 默认表情已设置为: ${htmlEscape(this.config.defaultEmoji)}`;
          }
          break;

        case "size":
          const size = parseInt(value);
          if (isNaN(size) || size < 256 || size > 512) {
            message = `❌ 尺寸必须在 256-512 之间`;
          } else {
            this.config.size = size;
            updated = true;
            message = `✅ 贴纸尺寸已设置为: ${size}x${size}`;
          }
          break;

        case "quality":
          const quality = parseInt(value);
          if (isNaN(quality) || quality < 1 || quality > 100) {
            message = `❌ 质量必须在 1-100 之间`;
          } else {
            this.config.quality = quality;
            updated = true;
            message = `✅ 图片质量已设置为: ${quality}%`;
          }
          break;

        case "bg":
        case "background":
          if (!['transparent', 'white', 'black'].includes(value)) {
            message = `❌ 背景必须是: transparent/white/black`;
          } else {
            this.config.background = value;
            updated = true;
            message = `✅ 背景已设置为: ${value}`;
          }
          break;

        case "auto":
          if (!['on', 'off'].includes(value)) {
            message = `❌ 自动删除必须是: on/off`;
          } else {
            this.config.autoDelete = value === 'on';
            updated = true;
            message = `✅ 自动删除已${this.config.autoDelete ? '开启' : '关闭'}`;
          }
          break;

        case "format":
          if (!['webp', 'png'].includes(value.toLowerCase())) {
            message = `❌ 格式必须是: webp/png`;
          } else {
            this.config.format = value.toLowerCase() as 'webp' | 'png';
            updated = true;
            message = `✅ 输出格式已设置为: ${this.config.format}`;
          }
          break;

        case "compression":
        case "compressionlevel": {
          const level = parseInt(value);
          if (isNaN(level) || level < 0 || level > 9) {
            message = `❌ 压缩级别必须在 0-9 之间`;
          } else {
            this.config.compressionLevel = level;
            updated = true;
            message = `✅ 压缩级别已设置为: ${level}`;
          }
          break;
        }

        default:
          message = `❌ 未知配置选项: ${htmlEscape(option)}（可用: emoji/size/quality/bg/auto/format/compression）`;
      }

      if (updated) {
        await this.saveConfig();
      }

      await msg.edit({ text: message, parseMode: "html" });
    } catch (error: any) {
      await msg.edit({
        text: `❌ <b>配置失败:</b> ${htmlEscape(error.message)}`,
        parseMode: "html"
      });
    }
  }

  private async handleBatchConvert(msg: Api.Message): Promise<void> {
    const client = await getGlobalClient();
    if (!client) return;

    try {
      // 检查是否回复了消息
      if (!msg.replyTo || !('replyToMsgId' in msg.replyTo)) {
        await msg.edit({
          text: `❌ <b>请回复包含图片的消息</b>\n\n使用方法:\n1. 回复包含多张图片的消息\n2. 发送 <code>${mainPrefix}pts batch</code>`,
          parseMode: "html"
        });
        return;
      }

      await msg.edit({ text: "🔄 正在批量处理图片...", parseMode: "html" });

      // 获取回复的消息
      const replyMsgId = msg.replyTo.replyToMsgId;
      const messages = await safeGetMessages(client, msg.peerId!, {
        ids: [replyMsgId]
      } as any);

      if (!messages || messages.length === 0) {
        await msg.edit({ text: "❌ 无法获取回复的消息", parseMode: "html" });
        return;
      }

      const targetMsg = messages[0];
      let processedCount = 0;
      let failedCount = 0;

      // 处理消息中的所有媒体。相册成员本身也是 MessageMediaPhoto，
      // 必须先判 groupedId，否则 batch 永远只转一张。
      const targets: Api.Message[] = [];
      if ((targetMsg as any).groupedId) {
        const groupMessages = await safeGetMessages(client, msg.peerId!, {
          limit: 20,
          offsetId: targetMsg.id + 11,
        } as any);
        const seen = new Set<number>();
        for (const groupMsg of [targetMsg, ...groupMessages]) {
          if ((groupMsg as any).groupedId === (targetMsg as any).groupedId &&
              groupMsg.media instanceof Api.MessageMediaPhoto && !seen.has(groupMsg.id)) {
            seen.add(groupMsg.id);
            targets.push(groupMsg);
          }
        }
        targets.sort((a, b) => a.id - b.id);
      } else if (targetMsg.media instanceof Api.MessageMediaPhoto) {
        targets.push(targetMsg);
      }

      for (const target of targets.slice(0, 10)) {
        const result = await this.processImage(target, this.config.defaultEmoji);
        if (!result) { failedCount++; continue; }
        try {
          await client.sendFile(msg.peerId!, {
            file: result.path,
            attributes: [new Api.DocumentAttributeSticker({
              alt: this.config.defaultEmoji,
              stickerset: new Api.InputStickerSetEmpty()
            })],
            replyTo: msg.id
          });
          processedCount++;
        } catch {
          failedCount++;
        } finally {
          if (fs.existsSync(result.path)) fs.unlinkSync(result.path);
        }
        await sleep(500); // 避免发送过快
      }

      const resultMessage = processedCount > 0 
        ? `✅ <b>批量转换完成</b>\n\n成功: ${processedCount} 张\n失败: ${failedCount} 张`
        : `❌ 未找到可转换的图片`;

      await msg.edit({ text: resultMessage, parseMode: "html" });

      if (this.config.autoDelete && processedCount > 0) {
        await sleep(3000);
        await msg.delete();
      }
    } catch (error: any) {
      console.error("[pic_to_sticker] 批量转换失败:", error);
      await msg.edit({
        text: `❌ <b>批量转换失败:</b> ${htmlEscape(error.message)}`,
        parseMode: "html"
      });
    }
  }

  private async convertSingleImage(msg: Api.Message, emoji: string): Promise<void> {
    const client = await getGlobalClient();
    if (!client) return;

    try {
      let targetMsg = msg;
      
      // 检查是否回复了消息
      if (msg.replyTo && 'replyToMsgId' in msg.replyTo && msg.replyTo.replyToMsgId) {
        const replyMsgId = msg.replyTo.replyToMsgId;
        const messages = await safeGetMessages(client, msg.peerId!, {
          ids: [replyMsgId]
        });
        
        if (messages && messages.length > 0) {
          targetMsg = messages[0];
        }
      }

      // 检查是否有图片
      if (!targetMsg.media || !(targetMsg.media instanceof Api.MessageMediaPhoto)) {
        await msg.edit({
          text: `❌ <b>请回复包含图片的消息</b>\n\n使用方法：\n1. 回复包含图片的消息\n2. 发送 <code>${mainPrefix}pts</code> 或 <code>${mainPrefix}pts [表情]</code>`,
          parseMode: "html"
        });
        return;
      }

      await msg.edit({ text: "🔍 正在分析图片...", parseMode: "html" });

      // 处理图片
      const result = await this.processImage(targetMsg, emoji);
      if (!result) {
        await msg.edit({ text: "❌ 图片处理失败", parseMode: "html" });
        return;
      }

      await msg.edit({ text: "📤 正在发送贴纸...", parseMode: "html" });

      // 发送贴纸（失败也要清理临时文件）
      try {
        await client.sendFile(msg.peerId!, {
          file: result.path,
          attributes: [
            new Api.DocumentAttributeSticker({
              alt: emoji,
              stickerset: new Api.InputStickerSetEmpty()
            })
          ],
          replyTo: msg.id
        });
      } finally {
        if (fs.existsSync(result.path)) {
          fs.unlinkSync(result.path);
        }
      }

      // 自动删除原消息
      if (this.config.autoDelete) {
        await msg.delete();
      } else {
        await msg.edit({ text: `✅ 贴纸已发送 ${htmlEscape(emoji)}`, parseMode: "html" });
      }

    } catch (error: any) {
      console.error("[pic_to_sticker] 转换失败:", error);
      
      let errorMsg = "❌ <b>转换失败</b>";
      
      if (error.message?.includes('MEDIA_INVALID')) {
        errorMsg = "❌ <b>无效的媒体文件</b>";
      } else if (error.message?.includes('FILE_PARTS_INVALID')) {
        errorMsg = "❌ <b>文件损坏或格式不支持</b>";
      } else if (error.message?.includes('PHOTO_INVALID')) {
        errorMsg = "❌ <b>无效的图片文件</b>";
      } else if (error.message?.includes('FLOOD_WAIT')) {
        const waitTime = parseInt(error.message.match(/\d+/)?.[0] || "60");
        errorMsg = `❌ <b>请求过于频繁</b>\n\n请等待 ${waitTime} 秒后重试`;
      }
      
      await msg.edit({ text: errorMsg, parseMode: "html" });
    }
  }

  private async processImage(msg: Api.Message, emoji: string): Promise<{ path: string } | null> {
    const client = await getGlobalClient();
    if (!client || !msg.media) return null;

    try {
      const timestamp = Date.now();
      const originalPath = path.join(this.tempDir, `pic_${timestamp}_${Math.random().toString(36).substring(7)}.jpg`);
      const ext = this.config.format === 'png' ? 'png' : 'webp';
      const stickerPath = path.join(this.tempDir, `sticker_${timestamp}_${Math.random().toString(36).substring(7)}.${ext}`);

      // 下载图片
      const buffer = await client.downloadMedia(msg.media, {
        outputFile: originalPath
      });

      if (!buffer || !fs.existsSync(originalPath)) {
        console.error("[pic_to_sticker] 下载失败");
        return null;
      }
      if (fs.statSync(originalPath).size > 20 * 1024 * 1024) {
        console.error("[pic_to_sticker] 图片过大（>20MB），拒绝处理");
        fs.unlinkSync(originalPath);
        return null;
      }

      // 使用 sharp 处理图片
      try {
        // 获取图片信息
        const metadata = await sharp(originalPath, { limitInputPixels: 50_000_000 }).metadata();
        const isAnimated = metadata.pages && metadata.pages > 1;

        if (isAnimated) {
          // 处理动图（GIF）
          await (sharp(originalPath, { animated: true, limitInputPixels: 50_000_000 }) as any)
            .resize(this.config.size, this.config.size, {
              fit: 'contain',
              background: this.config.background === 'transparent' 
                ? { r: 0, g: 0, b: 0, alpha: 0 }
                : this.config.background === 'white'
                ? { r: 255, g: 255, b: 255, alpha: 1 }
                : { r: 0, g: 0, b: 0, alpha: 1 }
            })
            [this.config.format === 'png' ? 'png' : 'webp'](
              this.config.format === 'png'
                ? { compressionLevel: this.config.compressionLevel }
                : { quality: this.config.quality, effort: this.config.compressionLevel }
            )
            .toFile(stickerPath);
        } else {
          // 处理静态图片
          let pipeline = sharp(originalPath, { limitInputPixels: 50_000_000 })
            .resize(this.config.size, this.config.size, {
              fit: 'contain',
              background: this.config.background === 'transparent' 
                ? { r: 0, g: 0, b: 0, alpha: 0 }
                : this.config.background === 'white'
                ? { r: 255, g: 255, b: 255, alpha: 1 }
                : { r: 0, g: 0, b: 0, alpha: 1 }
            });

          // 确保输出为正方形
          pipeline = pipeline.extend({
            top: 0,
            bottom: 0,
            left: 0,
            right: 0,
            background: this.config.background === 'transparent' 
              ? { r: 0, g: 0, b: 0, alpha: 0 }
              : this.config.background === 'white'
              ? { r: 255, g: 255, b: 255, alpha: 1 }
              : { r: 0, g: 0, b: 0, alpha: 1 }
          });

          // 转换为 WebP
          await (pipeline as any)[this.config.format === 'png' ? 'png' : 'webp'](
              this.config.format === 'png'
                ? { compressionLevel: this.config.compressionLevel }
                : { quality: this.config.quality, effort: this.config.compressionLevel, lossless: false }
            )
            .toFile(stickerPath);
        }

        // 检查输出文件（原图先保留：超限重压还要用，旧代码先删后读必失败）
        if (!fs.existsSync(stickerPath)) {
          console.error("[pic_to_sticker] 转换失败，输出文件不存在");
          return null;
        }

        // 检查文件大小（Telegram 贴纸限制）
        const stats = fs.statSync(stickerPath);
        if (stats.size > 512 * 1024 && this.config.format !== 'png') {
          console.log("[pic_to_sticker] 文件过大，尝试降低质量...");
          await sharp(originalPath, { limitInputPixels: 50_000_000 })
            .resize(this.config.size, this.config.size, {
              fit: 'contain',
              background: { r: 0, g: 0, b: 0, alpha: 0 }
            })
            .webp({
              quality: Math.floor(this.config.quality * 0.7),
              effort: 6
            })
            .toFile(stickerPath);
        }

        if (fs.existsSync(originalPath)) fs.unlinkSync(originalPath);
        return { path: stickerPath };

      } catch (sharpError: any) {
        console.error("[pic_to_sticker] Sharp 处理失败:", sharpError);
        
        // 清理文件
        if (fs.existsSync(originalPath)) {
          fs.unlinkSync(originalPath);
        }
        if (fs.existsSync(stickerPath)) {
          fs.unlinkSync(stickerPath);
        }
        
        return null;
      }

    } catch (error) {
      console.error("[pic_to_sticker] 处理图片失败:", error);
      return null;
    }
  }

  // Panel Settings Adapter
  panelAdapter: PanelSettingsAdapter = {
    id: "pic_to_sticker",
    title: "pic_to_sticker",
    description: "图片转贴纸配置",
    category: "插件配置",
    icon: "🖼️",
    getSchema: (): PanelSettingField[] => [
      {
            "key": "defaultEmoji",
            "label": "默认表情",
            "type": "string",
            "default": "🙂",
            "description": "贴纸默认使用的表情"
      },
      {
            "key": "quality",
            "label": "质量",
            "type": "number",
            "min": 1,
            "max": 100,
            "default": 90,
            "description": "图片质量，值越高画质越好"
      },
      {
            "key": "format",
            "label": "格式",
            "type": "select",
            "options": [
                  {
                        "value": "webp",
                        "label": "WebP"
                  },
                  {
                        "value": "png",
                        "label": "PNG"
                  }
            ],
            "description": "贴纸输出格式"
      },
      {
            "key": "size",
            "label": "尺寸",
            "type": "number",
            "min": 256,
            "max": 512,
            "default": 512,
            "description": "贴纸边长（像素）"
      },
      {
            "key": "background",
            "label": "背景色",
            "type": "select",
            "options": [
                  { "value": "transparent", "label": "透明" },
                  { "value": "white", "label": "白色" },
                  { "value": "black", "label": "黑色" }
            ],
            "default": "transparent",
            "description": "贴纸背景（与命令 config bg 一致）"
      },
      {
            "key": "autoDelete",
            "label": "自动删除命令消息",
            "type": "boolean",
            "default": false,
            "description": "转换后自动删除 pts 命令消息（不删除原图）；新装默认关闭"
      },
      {
            "key": "compressionLevel",
            "label": "压缩级别",
            "type": "number",
            "min": 0,
            "max": 9,
            "default": 6,
            "description": "压缩级别 0~9：PNG 为压缩等级，WebP 为压缩努力程度"
      }
],
    // Panel must read/write the live in-memory config: a separate db
    // instance was invisible to the plugin and got overwritten by the
    // next saveConfig() from a chat command.
    getValues: async (): Promise<Record<string, unknown>> => {
      return { ...this.config } as unknown as Record<string, unknown>;
    },
    setValues: async (patch: Record<string, unknown>): Promise<void> => {
      this.config = this.sanitizeConfig({ ...this.config, ...(patch as Partial<PicToStickerConfig>) });
      await this.saveConfig();
    },
  };
}

export default new PicToStickerPlugin();
