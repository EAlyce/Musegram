// @musegram-plugin-version: 1.0.2
import { Plugin } from "@utils/pluginBase";
import { Api, TelegramClient } from "teleproto";
import { safeGetReplyMessage } from "@utils/safeGetMessages";
import { getPrefixes } from "@utils/pluginManager";
const mainPrefix = getPrefixes()[0];

import { htmlEscape } from "@utils/htmlEscape";

const gt = async (msg: Api.Message) => {
  let translate: any;

  try {
    // 动态导入翻译库
    const translateModule = await import("@vitalets/google-translate-api");
    translate = translateModule.translate || translateModule.default;

    if (!translate || typeof translate !== "function") {
      await msg.edit({
        text: "❌ 翻译服务未正确加载，请检查网络连接或重启程序",
        parseMode: "html",
      });
      return;
    }
  } catch (importError: any) {
    console.error("Failed to import translation service:", importError);
    await msg.edit({
      text: `❌ <b>翻译服务加载失败:</b> ${htmlEscape(String(importError.message || importError))}`,
      parseMode: "html",
    });
    return;
  }

  try {
    // 按首词切分，保留原文的换行与多空格
    const rest = (msg.message || "").replace(/^\S+\s*/, "");
    const firstWord = (rest.match(/^\S+/) || [""])[0];
    let text = "";
    let target = "zh-CN";

    if (["h", "help"].includes(firstWord.toLowerCase()) && rest.trim() === firstWord) {
      await msg.edit({
        text: `📘 <b>使用说明：</b>

<b>基本用法：</b>
• <code>${mainPrefix}gt [文本]</code> - 翻译为中文（默认）
• <code>${mainPrefix}gt en [文本]</code> - 翻译为英文

<b>回复消息翻译：</b>
• <code>${mainPrefix}gt</code> 或 <code>${mainPrefix}gt en</code>

<b>示例：</b>
1. <code>${mainPrefix}gt Hello world</code>
2. <code>${mainPrefix}gt en 你好，世界</code>
3. 回复英文消息后 <code>${mainPrefix}gt</code>`,
        parseMode: "html",
      });
      return;
    }

    if (firstWord.toLowerCase() === "en") {
      target = "en";
      text = rest.slice(firstWord.length).replace(/^\s+/, "");
    } else {
      text = rest;
    }

    // If no text provided, try to get from replied message
    if (!text.trim()) {
      try {
        const reply = await safeGetReplyMessage(msg);
        if (reply && reply.text) {
          text = reply.text.trim();
        } else {
          await msg.edit({
            text: "❌ 请提供要翻译的文本或回复一条消息",
            parseMode: "html",
          });
          return;
        }
      } catch (replyError: any) {
        console.error("Failed to get reply message:", replyError);
        await msg.edit({
          text: "❌ 请提供要翻译的文本（无法获取回复消息）",
          parseMode: "html",
        });
        return;
      }
    }

    // 验证文本长度
    if (text.length > 5000) {
      await msg.edit({
        text: "❌ 文本过长，请保持在5000字符以内",
        parseMode: "html",
      });
      return;
    }

    // Show translating message
    await msg.edit({
      text: "🔄 <b>翻译中...</b>",
      parseMode: "html",
    });

    // Perform translation using @vitalets/google-translate-api
    let result;
    let translated;

    try {
      // 设置超时和重试机制
      const translateOptions = {
        to: target,
        fetchOptions: { signal: AbortSignal.timeout(10000) },
      };

      result = await translate(text, translateOptions);
      translated = result?.text || result;

      if (
        !translated ||
        typeof translated !== "string" ||
        translated.trim() === ""
      ) {
        throw new Error("翻译结果为空或格式错误");
      }

      // 检查翻译质量（避免原文和译文完全相同）
      if (translated.trim() === text.trim() && text.length > 10) {
        console.warn("翻译结果与原文相同，可能翻译失败");
      }
    } catch (translateError: any) {
      console.error("Translation API error:", translateError);

      // 分类处理不同类型的错误
      let errorMsg = "翻译服务暂时不可用";
      const errorStr = String(translateError.message || translateError);

      if (errorStr.includes("timeout") || errorStr.includes("TIMEOUT")) {
        errorMsg = "翻译请求超时，请稍后重试";
      } else if (errorStr.includes("network") || errorStr.includes("NETWORK")) {
        errorMsg = "网络连接失败，请检查网络连接";
      } else if (errorStr.includes("rate limit") || errorStr.includes("429")) {
        errorMsg = "请求过于频繁，请稍后重试";
      }

      throw new Error(errorMsg);
    }

    // Send result
    const targetLang = target === "zh-CN" ? "中文" : "英文";
    const originalPreview =
      text.length > 50 ? text.substring(0, 50) + "..." : text;

    await msg.edit({
      text: `🌐 <b>翻译结果</b> (→ ${targetLang})

<b>原文:</b>
<code>${htmlEscape(originalPreview)}</code>

<b>译文:</b>
${htmlEscape(translated.length > 3500 ? translated.slice(0, 3500) + "\n…（译文过长，已截取前 3500 字符，共 " + translated.length + " 字符）" : translated)}`,
      parseMode: "html",
    });
  } catch (error: any) {
    console.error("Translation error:", error);
    const errorMessage = error.message || String(error);
    const displayError =
      errorMessage.length > 100
        ? errorMessage.substring(0, 100) + "..."
        : errorMessage;

    await msg.edit({
      text: `❌ <b>翻译失败:</b> ${htmlEscape(displayError)}`,
      parseMode: "html",
    });
  }
};

class GtPlugin extends Plugin {

  description: string = `🌐 <b>谷歌翻译</b>\n\n• <code>${mainPrefix}gt [文本]</code> - 翻译为中文（默认）\n• <code>${mainPrefix}gt en [文本]</code> - 翻译为英文\n• 回复一条消息发 <code>${mainPrefix}gt</code> / <code>${mainPrefix}gt en</code> - 翻译被回复消息\n• <code>${mainPrefix}gt help</code> - 查看帮助\n\n文本上限 5000 字符。\n\n示例：<code>${mainPrefix}gt Hello world</code>、<code>${mainPrefix}gt en 你好，世界</code>`;
  cmdHandlers: Record<string, (msg: Api.Message) => Promise<void>> = {
    gt,
  };
}

export default new GtPlugin();
