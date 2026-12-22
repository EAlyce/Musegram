# Musegram App（Android）

面板的 Android 客户端，arm64-v8a 安装包。无需经过 Telegram 小程序，
输入面板首页生成的 App 登录 Token 即可连接自己的 Musegram 面板。

## 使用

1. 在 Telegram 打开面板小程序，首页「App 登录 Token」卡片复制 Token。
2. 安装 APK，粘贴 Token，点「连接」。
3. Token 内含面板地址与登录密钥，换取 30 天会话后载入面板。
   Token 轮换或撤销后，已登录 App 在会话过期后需重新输入新 Token。
4. 面板内按返回键到根页面，可断开连接并清除本机 Token。

## 安全说明

- Token 为 AES-256-GCM 包装的配对串（`mg1.…`），内含面板地址与
  256 位随机密钥；持有 Token 等于 Owner 登录，勿外泄、勿截图分享。
- 传输走 HTTPS；服务端仅 Owner 可生成、轮换、撤销 Token，
  轮换后旧 Token 立即失效；兑换接口按 IP 限流。
- Token 在手机上以 Android Keystore 密钥加密保存，不明文落盘。
- 隧道模式下地址会变：地址变化后需回面板首页复制新 Token 重新连接；
  固定域名用户不受影响。

## 版本规则

主版本跟仓库走（`package.json` 的 SemVer），小版本为构建时间
（年月日时分，Asia/Shanghai）：文件名
`Musegram-<主版本>_<年月日时分>.apk`，versionName 与文件名逐字
一致。面板功能由服务端下发，App 只是外壳，服务端升版不需要
重装 App；面板概览同时显示面板版本与客户端版本。完整规范见
仓库 `docs/VERSIONING.md`。

## 构建

需要 JDK 17、Android SDK（build-tools 34、platform android-34）、clang、zip。

```bash
cd android
ANDROID_SDK=/path/to/sdk bash build.sh
# 产物：Musegram-<Musegram版本>_<年月日时分>.apk，如 Musegram-0.5.0_202612221711.apk
```

签名默认用本地生成的 `debug.keystore`；正式分发请用自己的 keystore，
通过 `KEYSTORE` / `KEYSTORE_PASS` 环境变量指定。

## 视频播放与 FFmpeg

- 面板内 HTML5 视频全屏按钮可用（横屏 + 沉浸式，返回键退出全屏）。
- OpenList 视频预览在 App 内多一个「全屏播放」按钮：原生横屏沉浸播放，
  先直连流式播放；MediaPlayer 不支持的格式（mkv/avi/hevc 等）自动用
  FFmpeg 转码为缓存 mp4（libx264 + aac，带进度与取消）后播放，
  转码缓存自动清理（24 小时 / 500MB 上限）。
- FFmpeg 为全量版：`dev.ffmpegkit-maintained:ffmpeg-kit-full-gpl:8.1.7`
  （原 com.arthenica ffmpeg-kit 已下架，此为维护 fork，API 不变），
  含 x264/x265/libass 等全部外部库，许可 GPL-3.0（full-gpl 为 copyleft，
  分发 APK 需遵守 GPL-3.0）。构建时按 pinned 版本 + sha256 从 Maven
  Central 下载 AAR（不入库），只打包 arm64-v8a 的 .so；
  运行时依赖 `com.arthenica:smart-exception-java/common:0.2.1` 同样 pinned 下载。
- 体积：引入全量 FFmpeg 后 APK 从约 33KB 增至约 17MB
  （arm64 .so 原始约 36MB，zip 压缩后计入 APK）。

## 本地乐观缓存

- 面板壳文件（index.html / app.js / styles.css / logo）缓存在
  App 私有目录，启动时由 WebView 拦截直接从本地磁盘秒开，
  会话 Token 同样本地加密缓存且未过期时跳过连接往返。
- 后台请求服务端 `/app-manifest.json` 对比：带 `If-None-Match`，
  无改动返回 304、零下载继续用缓存；有改动只下载 sha256
  不同的文件，校验后原子替换，页面随后自动刷新一次应用更新。
- 首次启动无缓存时走网络加载并在后台填充缓存；断开连接会
  清除本机 Token、会话与壳缓存。离线时缓存壳仍可打开，
  数据接口恢复网络后自动可用。
