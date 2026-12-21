# Musegram 第三方插件源标准格式与商城排版规范

格式版本：v1。适用范围：EAlyce/Musegram 单仓框架、`.tpm` 命令、Bot 面板商城、第三方插件源仓库作者。
配套文件：`docs/plugin-source.schema.json`（清单 JSON Schema）、`docs/templates/plugin-source-README.md`（源仓库 README 模板）、`scripts/validate-plugin-source.mjs`（校验工具）。

## 一、现状与目标

现状：官方源为单仓 `plugins.json` 清单（123 个官方功能插件，
`plugins-available/` 下载未启用、`plugins/` 已启用）；支持注册多个
第三方源，配置存 `assets/tpm/sources.json`，清单经 schema 校验，
下载强制校验 SHA-256（清单声明时），商城按源收纳为标签页，
第三方以红色标识区分。

目标：

1. 定义第三方插件源标准格式 v1，官方源与第三方源共用同一清单 schema，旧格式兼容。
2. 支持注册多个第三方源，源的添加、解析、校验、冲突处理规则明确。
3. 商城改为收纳式标签页：每个插件源一个可切换标签（官方源、第三方源各自收纳），
   点标签展开该源插件列表，列表不混排；第三方源标签带红色标识与来源信息。
4. 安全与信任：第三方标红、下载哈希校验、更新覆盖前备份、权限提示、安装前确认。

## 二、第三方插件源仓库标准结构

```text
your-musegram-plugins/
├── README.md          # 必备，按第四节模板编写
├── LICENSE            # 必备，注明插件许可证
├── plugins.json       # 必备，插件清单（标准格式 v1，见第三节）
└── plugins/           # 插件文件目录（推荐名；也可用 plugins-available/）
    ├── example.ts
    └── another.ts
```

规则：

- 仓库必须公开可访问，清单与插件文件均通过 HTTPS 拉取。
- 插件文件为单个 `.ts` 文件，文件名即插件名，命名规则
  `^[A-Za-z0-9][A-Za-z0-9_-]*$`，建议全小写下划线分隔。
- 一个插件一个文件，不依赖仓库内其他文件；需要的 pnpm 依赖在 README 与
  清单 `dependencies` 字段中声明。
- 不得包含 session、token、密钥、个人配置；配置项通过插件帮助文本说明，
  由使用者填入自己的运行环境。

## 三、清单文件 schema（plugins.json，格式 v1）

### 3.1 标准格式（信封式，推荐）

```json
{
  "$schema": "https://raw.githubusercontent.com/EAlyce/Musegram/main/docs/plugin-source.schema.json",
  "formatVersion": 1,
  "source": {
    "id": "example-plugins",
    "name": "示例插件源",
    "author": "example",
    "homepage": "https://github.com/example/your-musegram-plugins",
    "description": "一句话说明本源收录范围"
  },
  "plugins": {
    "example": {
      "version": "1.0.0",
      "desc": "一句话描述插件用途",
      "author": "example",
      "sha256": "<插件文件内容的 SHA-256，64 位小写十六进制>",
      "url": "https://raw.githubusercontent.com/example/your-musegram-plugins/main/plugins/example.ts",
      "license": "MIT",
      "homepage": "https://github.com/example/your-musegram-plugins",
      "minMusegramVersion": "0.3.0",
      "permissions": ["network"],
      "commands": [".example"],
      "dependencies": []
    }
  }
}
```

字段规范：

| 字段 | 必填 | 规范 |
| --- | --- | --- |
| `formatVersion` | 是 | 整数，当前为 `1`；高于框架支持版本时整源拒绝并提示 |
| `source.id` | 是 | 源唯一标识，`^[a-z0-9][a-z0-9_-]*$`，不得为 `official` |
| `source.name` | 是 | 源显示名，1–40 字，商城标签页标题 |
| `source.author` | 是 | 源作者名，1–40 字 |
| `source.homepage` | 否 | HTTPS 链接，商城来源信息展示 |
| `source.description` | 否 | 一句话说明，≤120 字 |
| `plugins.<name>.version` | 是 | SemVer `x.y.z`，与文件头版本一致 |
| `plugins.<name>.desc` | 是 | 一句话描述，≤120 字，纯文本，不含 HTML |
| `plugins.<name>.sha256` | 是 | 文件内容 SHA-256，下载后强制校验 |
| `plugins.<name>.url` | 是 | HTTPS 直链，指向插件 `.ts` 文件 |
| `plugins.<name>.author` | 否 | 插件作者，缺省用 `source.author` |
| `plugins.<name>.license` | 否 | SPDX 标识，如 `MIT`、`LGPL-2.1-only` |
| `plugins.<name>.homepage` | 否 | HTTPS 链接 |
| `plugins.<name>.minMusegramVersion` | 否 | SemVer，框架版本不足时商城标注且拒绝安装 |
| `plugins.<name>.permissions` | 否 | 权限声明数组，取值见 5.3 |
| `plugins.<name>.commands` | 否 | 插件注册的命令列表，如 `[".example"]` |
| `plugins.<name>.dependencies` | 否 | 额外依赖包名数组 |

### 3.2 兼容格式（旧式平铺清单）

无信封、顶层即插件映射的旧清单继续可用：

```json
{ "example": { "version": "1.0.0", "desc": "…", "sha256": "…", "url": "https://…" } }
```

兼容规则：源 id 由仓库地址推导（`owner-repo`），源名取仓库名，作者取 owner；
条目缺 `version`/`sha256` 时按旧逻辑处理（内容比对更新），但商城标注「旧格式源」，
校验工具给出警告。官方源清单即此格式的超集（`source: "official"`），保持兼容。

### 3.3 条目校验规则（框架侧强制）

- 插件名不合规、条目非对象、`url` 非 HTTPS、URL 含账号密码：条目剔除并记录警告。
- `version` 非 SemVer、`sha256` 非 64 位十六进制：条目剔除（标准格式）；
  旧格式缺失时降级兼容并警告。
- `desc` 清洗：剥 HTML 标签、压缩空白、截断 120 字；空描述显示「暂无描述」。
- 第三方条目自称 `source: "official"` 一律改判第三方，不得冒充官方。
- 单源插件数上限 500，单插件文件上限 2 MB，超限拒绝。
- 未知字段忽略，向前兼容。

### 3.4 插件文件头元数据

插件文件首部注释块，版本行为必填，其余推荐：

```ts
// @musegram-plugin-version: 1.0.0
// @musegram-plugin-author: example
// @musegram-plugin-source: example-plugins
// @musegram-plugin-desc: 一句话描述插件用途
```

- `@musegram-plugin-version` 必须与清单 `version` 一致，不一致以清单为准并警告。
- 本地文件与清单同名同版本但哈希不一致，判定为本地修改版（第三方），
  更新覆盖前备份（沿用现有规则）。

## 四、内容排版标准

### 4.1 第三方源 README 模板

仓库提供 `docs/third-party-plugin-source.md` 全文规范与
`docs/templates/plugin-source-README.md` 可复制模板，结构固定为：

1. 标题与一句话定位；第三方声明（非官方、风险自负）。
2. 添加方式：`.tpm source add <仓库URL>` 与面板商城「插件源」入口，二选一写明。
3. 插件清单表：名称 / 版本 / 描述 / 权限 / 命令，名称字母序。
4. 配置说明：各插件需要的 apiKey、环境变量，只写变量名不写真实值。
5. 安全说明：权限含义、数据去向、第三方服务调用。
6. 许可证与作者联系方式。

排版要求：专业书面语；标题层级不超过三级；命令一条一行放代码块方便复制；
不使用口语化宣传语；插件数量等易变数字由清单生成或不写死。

### 4.2 插件描述规范

- 一句话、动宾结构、≤120 字，如「定时发送/转发/复制消息」。
- 不含 HTML、Markdown 链接、表情符号堆叠；可保留单个功能图标表情。
- 写清作用对象与触发方式，不写实现细节与广告语。

### 4.3 商城展示排版（收纳式标签页）

商城「远程」页改为按源收纳的标签页，不再混排：

- 顶部源标签栏横向滚动：`官方源` 在首位，其后按注册顺序排列第三方源，
  末位为「本地第三方」（不在任何源清单中的本地插件）。
- 每个标签显示源名与插件数；第三方源标签带红色圆点标识，
  选中态下划线/胶囊高亮，切换有滑动动画。
- 点标签展开该源列表：列表头为来源信息卡（源名、作者、主页链接、描述、
  插件数、格式版本；第三方源整卡红色边框并标注「第三方源，非官方」）。
- 源内插件卡片沿用现有排版：名称 + 状态徽章（已装/本地/未装）+
  第三方红色徽章（第三方源内全部显示）+ 有更新徽章；描述一行截断；
  版本行「本地 vX · 远程 vY」；作者与权限以小字行展示
  （如「作者 example · 权限：网络」）。
- 同名冲突（第三方源与官方源同名）卡片标注「与官方源同名，安装将使用本源版本」。
- 搜索在当前源内过滤；统计条显示当前源计数。
- 「已安装」页保持现有列表，第三方插件继续红色徽章，并标注所属源名。
- 「插件源」按钮打开源管理：列出官方源与全部第三方源（名称、作者、地址、
  插件数、格式），可添加（输入仓库 URL，校验通过才注册）、移除单个源。

## 五、安全与信任

### 5.1 标记

- 官方源插件无第三方标记；第三方源插件、本地修改版、清单外本地插件
  一律红色「第三方」徽章（商城）/ `[第三方]`（`.tpm` 文本）。
- 源标签与来源信息卡对第三方源做红色标识，安装前不可误认。

### 5.2 校验与覆盖

- 下载后强制校验 SHA-256 与清单一致，不一致拒绝写入并报错（旧格式无哈希时
  跳过并在结果中注明「未校验哈希」）。
- 仅 HTTPS；URL 含凭据、重定向到非 HTTPS 时拒绝。
- 更新覆盖第三方/本地修改版前备份到 `backups/third-party/` 并告知路径（现有）。
- 卸载不直接删除：官方移回 `plugins-available/`，第三方移入备份（现有）。

### 5.3 权限声明与提示

`permissions` 取值：`network`（访问外部网络）、`filesystem`（读写本地文件）、
`exec`（执行系统命令）、`telegram-admin`（封禁/删除等管理操作）、
`credentials`（需要填写密钥类配置）。商城卡片展示权限小字；
面板安装第三方插件时先弹确认框，列明源名、作者、权限与
「第三方插件可访问你的 Telegram 账号与服务器」提示，确认后才安装。
`.tpm i` 安装第三方插件时结果消息附带来源与权限一行。

### 5.4 信任边界

- 添加源即信任该源全部插件代码；框架不做代码审查，校验只保证
  「下载到的就是清单声明的」。
- 源作者更换清单哈希即视为新版本内容，使用者更新时可见版本变化。

## 六、源注册与冲突规则

- 注册方式：`.tpm source add <仓库URL>`、面板「插件源」添加；
  支持 GitHub 仓库地址（自动转 raw 清单地址）与清单直链。
- 可注册多个第三方源，配置存 `assets/tpm/sources.json`；
  旧 `assets/tpm/source.json` 单源配置自动迁移为列表首项。
- 命令保持扁平：`.tpm source` 查看全部、`.tpm source add <url>` 添加、
  `.tpm source remove <源id>` 移除单个、`.tpm source remove` 清除全部第三方源。
- 同名冲突：后注册源覆盖先注册源，第三方源覆盖官方源（沿用现有
  「同名优先自定义源」语义）；被覆盖条目在商城对应源标签内标注冲突，
  安装以胜出条目为准。
- 源拉取失败：该源标签显示「拉取失败」与重试，不影响其他源与官方源；
  官方源失败时回退本地清单（现有）。

## 七、兼容官方源

- 官方清单维持现有平铺格式与字段，框架将其识别为 id=`official` 的内置源，
  标签固定首位，不可移除。
- 官方插件安装、更新、卸载、备份语义不变。
- 已删除的旧插件仓库回退地址移除，避免向不存在仓库发请求。

## 八、合规校验

发布源仓库前运行校验工具，零错误方可发布：

```bash
node scripts/validate-plugin-source.mjs <源仓库目录>
```

校验内容：仓库结构、清单 schema、条目字段、插件文件头版本、SHA-256 哈希、
README 必备段落。框架侧添加源时执行同一套条目校验，非法条目剔除并警告，
结构错误整源拒绝。
