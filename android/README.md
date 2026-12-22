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

## 构建

需要 JDK 17、Android SDK（build-tools 34、platform android-34）、clang、zip。

```bash
cd android
ANDROID_SDK=/path/to/sdk bash build.sh
# 产物：Musegram-<Musegram版本>_<年月日时分>.apk，如 Musegram-0.5.0_202612221711.apk
```

签名默认用本地生成的 `debug.keystore`；正式分发请用自己的 keystore，
通过 `KEYSTORE` / `KEYSTORE_PASS` 环境变量指定。
