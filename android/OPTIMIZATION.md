# Musegram App 优化方案

## 目标
APK 风格与面板一致（iOS 18），体积小、启动快、WebView 流畅，512MB 级设备无压力。

## UI（与面板 styles.css 同源）
- 色板：iOS Blue #007AFF、背景 #F2F2F7/#000、卡片 #FFF/#1C1C1E、次级文字 #6C6C70/#98989F
- 大圆角：卡片 24dp、Logo 24dp；按钮胶囊形（999dp），主按钮 filled、次按钮 tonal
- 按压反馈 scale .97 + 透明度，连接中按钮转圈文案与禁用态
- 状态栏/导航栏颜色随深浅色，图标明暗自适应；深浅色切换即时重绘登录页

## 构建优化（业界工具链等价 R8 release）
- javac -g:none 去调试信息；d8 --release 优化 dex
- aapt2 --no-version-vectors/--no-version-transitions 减资源表
- clang -Os -ffunction-sections -Wl,--gc-sections，strip .so
- zip -9 压缩，zipalign -p 4 页对齐 .so，apksigner 签名校验
- apkanalyzer/aapt2 badging 验收体积与版本号

## WebView 优化
- 硬件加速层、缓存默认模式、图片自动加载、文本缩放锁定 100
- 安全收紧：关文件/内容访问、混合内容、地理位置、密码/表单保存、安全浏览开
- 生命周期：onPause/onResume/onDestroy/onTrimMemory 同步 WebView，防泄漏
- 渲染进程优先级 WAIVED 不强杀，后台不丢面板状态

## 版本格式
文件名 Musegram-<Musegram版本>_<年月日时分>.apk，versionName 同步，versionCode 为分钟时间戳单调递增。

## FFmpeg 与视频全屏
- 全量 FFmpeg：dev.ffmpegkit-maintained:ffmpeg-kit-full-gpl:8.1.7（GPL-3.0），
  build.sh pinned 下载 + sha256 校验，只打包 arm64-v8a .so，AAR 不入库；
  APK 体积约 33KB → 约 17MB（17,892,913 字节，202612221725 构建）。
- HTML5 video 全屏：WebChromeClient onShowCustomView/onHideCustomView，
  横屏沉浸，返回键先退出全屏。
- 原生全屏：JS 桥 MusegramNative.playVideo(url, title) → VideoActivity，
  VideoView 带 Cookie 直连流式播放，失败自动 FFmpegKit 转码缓存 mp4
  （libx264+aac，进度/取消，缓存 24h/500MB 自动清理）。

## 本地乐观缓存
- PanelCache：壳文件本地拦截秒开 + /app-manifest.json 后台
  ETag 对比（304 零下载）+ 仅下载 sha256 变更文件、校验原子替换、
  变更后自动刷新一次；会话本地加密缓存未过期跳过 exchange 往返，
  临近过期后台静默续期注入 localStorage。
- telegram-web-app.js 在 App 内本地空桩（面板 JS 有可选链守卫），
  不占关键路径。
