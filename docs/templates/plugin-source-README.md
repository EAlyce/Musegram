# <源名称> — Musegram 第三方插件源

一句话说明本源收录范围。

> 本仓库为第三方插件源，非 Musegram 官方出品。插件代码由源作者维护，
> 使用者添加本源即信任其中全部插件，风险自负。格式规范见
> [Musegram 第三方插件源规范](https://github.com/EAlyce/Musegram/blob/main/docs/third-party-plugin-source.md)。

## 添加方式

在 Telegram 中发送（一条一条复制）：

```
.tpm source add https://github.com/<owner>/<repo>
.tpm source
.tpm i 插件名
```

或在 Bot 面板商城点击「插件源」，添加本仓库地址。添加后商城按源标签页
收纳本源插件，第三方源带红色标识。

## 插件清单

| 名称 | 版本 | 描述 | 权限 | 命令 |
| --- | --- | --- | --- | --- |
| `example` | 1.0.0 | 一句话描述插件用途 | 网络 | `.example` |

## 配置说明

各插件需要的配置项只列变量名，真实值填入使用者自己的运行环境，
不得提交回本仓库。

| 插件 | 配置项 | 说明 |
| --- | --- | --- |
| `example` | `EXAMPLE_API_KEY` | 示例服务 API 密钥 |

## 安全说明

- 权限含义：`network` 访问外部网络；`filesystem` 读写本地文件；
  `exec` 执行系统命令；`telegram-admin` 封禁/删除等管理操作；
  `credentials` 需要填写密钥类配置。
- 数据去向：逐插件写明调用的第三方服务与发送的数据范围；无外部调用写「无」。
- 清单声明每个插件文件的 SHA-256，框架下载后强制校验。

## 许可证

插件许可证见仓库 `LICENSE` 文件。作者：<作者名>，联系方式：<主页或邮箱>。
