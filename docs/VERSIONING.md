# Musegram 版本管理规范

全项目只有一套版本规则。面板、安装包、仓库、Release 的主版本永远
是同一个数，不再各记各的。

## 唯一主版本

- 主版本唯一来源：仓库根目录 `package.json` 的 `version` 字段，
  格式为 SemVer `x.y.z`，每位不设上限。
- 升位规则：`feat:` 新功能升 minor；`feat!:` / `fix!:` /
  `BREAKING CHANGE:` 破坏性变更升 major；其余升 patch。
  0.x 阶段破坏性变更与新功能均升 minor，不自动进入 1.0.0，
  1.0.0 由人工设定。
- 任何地方禁止硬编码版本号：面板、帮助、更新检查、登录设备显示、
  User-Agent、安装包构建全部读取 `package.json`。

## 各端如何显示

| 对象 | 版本形式 | 示例 | 说明 |
| --- | --- | --- | --- |
| 仓库 / 框架 | `x.y.z` | `0.6.0` | `package.json` 唯一来源 |
| Git 标签 / Release | `vx.y.z` | `v0.6.0` | 与主版本逐字一致 |
| 面板概览 | `x.y.z(提交短号)` | `0.6.0(a1b2c3d)` | 括号内为运行代码的提交号，仅供排障，不是版本号 |
| Android 安装包文件名 | `Musegram-x.y.z_年月日时分.apk` | `Musegram-0.6.0_202612221730.apk` | 主版本跟仓库，小版本为构建时间（Asia/Shanghai） |
| Android versionName | `x.y.z_年月日时分` | `0.6.0_202612221730` | 与文件名逐字一致 |
| Android versionCode | 构建时间的分钟级 Unix 时间戳 | 单调递增整数 | 由文件名里的时间确定性推导，三者永远对得上 |
| 插件 | 各自 SemVer | `shift 1.3.0` | 独立于主版本，见下 |
| 协议层 teleproto | `1.<layer>.<patch>-musegram.<n>` | `1.237.0-musegram.2` | 独立仓库 musegram-proto 维护 |

## 安装包与面板的关系

- 面板页面由服务端下发，功能版本等于服务端主版本；App 只是外壳
  （登录、WebView、FFmpeg 原生播放），面板更新不需要重装 App。
- 因此 App 主版本表示「外壳基线版本」：重打包时取当时仓库主版本。
  服务端 daily-release 升版后，旧 App 仍可正常使用，面板概览会
  同时显示面板版本与客户端版本，两者不一致不代表故障。
- 每个 Release 至多附带一个 APK 附件，文件名带完整版本；新包
  替换旧包，不在同一 Release 里堆多个时间戳包。
- APK 必须用同一把签名密钥构建（密钥不入库）。CI 无密钥，
  daily-release 不自动附带 APK，避免产出无法覆盖安装的包；
  APK 由维护者在发版时构建并上传到对应 Release。

## 发版流程（唯一路径）

1. 代码提交推送 `main`（提交信息决定升位）。
2. 升 `package.json` 主版本，提交 `chore(release): vx.y.z [skip ci]`。
3. 打标签 `vx.y.z` 并创建 GitHub Release，源码包用 GitHub
   自动生成的 Source code，不手动打包上传重复包。
4. 用同一棵代码树构建 APK（`android/build.sh` 自动读主版本），
   上传为该 Release 的唯一 APK 附件。
5. 运行实例同步到同一提交并重启，面板概览版本与 Release 一致。

daily-release workflow 每日北京时间 01:00 自动执行第 2、3 步
（无新提交则跳过）；第 4 步因签名密钥原因人工执行。人工提前发版
时走同一流程，daily-release 当日见无新提交会自动跳过，不会重复发版。

## 插件与协议层（独立版本）

- 插件版本记录于 `plugins.json`，文件头
  `// @musegram-plugin-version: x.y.z` 与清单保持一致；
  变更时运行 `node scripts/plugin-manifest.mjs bump <插件名>`，
  推送前运行 `node scripts/plugin-manifest.mjs check`。
- 协议层在 EAlyce/musegram-proto 独立发版，`package.json` 以
  Release tarball 地址锁定，规则见该仓库 `docs/MAINTENANCE.md`。

## 校验

```bash
node scripts/version-check.mjs          # 校验主版本格式与各端引用一致
node scripts/version-check.mjs v0.6.0   # 额外校验标签与主版本一致
```
