<p align="center">
  <img src="docs/assets/logo.png" width="88" height="88" alt="Codey 图标" />
</p>

<h1 align="center">Codey</h1>

<p align="center">
  <strong>Codex 桌面客户端的增强启动器</strong><br />
  集中管理模型线路、账号、会话和扩展，查看用量并接收任务通知。
</p>

<p align="center">
  <a href="https://github.com/SuperGness/codey/releases/latest"><img src="https://img.shields.io/github/v/release/SuperGness/codey?style=flat-square&amp;color=0071e3&amp;label=release" alt="最新稳定版" /></a>
  <a href="https://github.com/SuperGness/codey/releases"><img src="https://img.shields.io/github/downloads/SuperGness/codey/total?style=flat-square&amp;color=0071e3&amp;label=downloads" alt="累计下载量" /></a>
  <a href="https://github.com/SuperGness/codey/stargazers"><img src="https://img.shields.io/github/stars/SuperGness/codey?style=flat-square&amp;color=0071e3&amp;label=stars" alt="GitHub Star 数" /></a>
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows-475569?style=flat-square" alt="支持 macOS 和 Windows" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--only-475569?style=flat-square" alt="AGPL-3.0-only 许可证" /></a>
</p>

<p align="center">
  <a href="https://github.com/SuperGness/codey/releases/latest"><strong>下载稳定版</strong></a> ·
  <a href="#功能">功能</a> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="#使用须知">使用须知</a> ·
  <a href="https://github.com/SuperGness/codey/issues">问题反馈</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/screenshot-dark.png" />
    <img src="docs/assets/screenshot-light.png" width="860" alt="Codey 控制台的线路与模型页：悬浮侧栏导航、供应商线路列表与模型目录" />
  </picture>
</p>

## 功能

### 在控制台集中管理

| 功能 | 可以做什么 |
| :--- | :--- |
| **模型线路** | 管理官方与第三方线路，在对话中切换模型、思考强度和速度档位。 |
| **官方账号** | 管理多个 ChatGPT 账号，查看额度和套餐到期时间，按需启用 Sign in with ChatGPT 官方直连。 |
| **用量分析** | 查询请求记录，分析模型用量、输出速度和错误。 |
| **会话管理** | 导入、导出会话，删除指定轮次并从备份恢复。 |
| **扩展管理** | 集中管理 MCP、Skill、可信 Codey 原生插件与 Codex 插件市场资源。 |
| **任务通知** | 通过飞书、企业微信、Telegram、ntfy 或微信 ClawBot 接收完成、失败和等待介入通知。 |
| **存储清理** | 查看 Codex 与 Codey 数据目录的空间去向，确认后永久清理已删除会话的残留、数据库空闲空间、运行临时文件、旧版本遗留数据、缓存、旧备份与日志；受保护内容可在再次确认后手动删除。 |
| **诊断与更新** | 检查和修复配置问题，按需关闭自动检查或选择稳定版、实验版更新。 |

### 在 Codex 中继续工作

| 功能 | 可以做什么 |
| :--- | :--- |
| **远程压缩** | 使用上游压缩或网关摘要，在满足历史完整性和容量条件时跨线路交接。 |
| **会话统计** | 常驻查看轮数、Token 用量、缓存命中和最近一轮的平均输出速度。 |
| **模型分工** | 按需将检索、开发和复核交给专用子代理，并调整各角色的模型与思考深度。 |
| **提示词优化** | 一键优化输入内容，结果可继续编辑。 |
| **编程规则** | 通过可选提示规则，减少不必要的兼容层、兜底代码和重复检查。 |
| **文件工具** | 可选启用 FastCtx，读取、搜索文件并批量替换内容。 |
| **桌面操作** | 解锁 Codex 内置 Computer Use 插件，支持官方与第三方模型操作本地桌面。 |

<details>
<summary><strong>扩展集成与维护能力</strong></summary>

<br />

| 功能 | 可以做什么 |
| :--- | :--- |
| **插件线路** | 通过可信插件扩展线路、密钥轮换和账号接入方式。 |
| **任务查询** | 通过授权接口查询正在运行和失败的任务数量。 |
| **发布管理** | 独立控制台支持正式版与实验版发布、定向推送和历史正式版回滚。 |

</details>

## 快速开始

1. 安装 Codex 桌面客户端。
2. [下载 Codey 稳定版](https://github.com/SuperGness/codey/releases/latest)并安装，支持 macOS 和 Windows。
3. 打开 Codey，它会自动启动 Codex，并在支持的版本中显示开场动画。
4. 在 Codex 中点击 Codey 按钮进入控制台；设置保存后在后台应用，生效结果和重启要求以界面提示为准。

macOS 安装后需要运行以下命令屏蔽签名校验：

```bash
sudo xattr -dr com.apple.quarantine /Applications/Codey.app
```

> [!IMPORTANT]
> 启动可能重启所选 Codex，请先结束正在运行的任务；仅支持可明确识别的客户端，多版本共存时需明确选择。

## 使用须知

> [!WARNING]
> 账号导出文件含登录凭据，第三方密钥及部分通知凭据以明文保存在本机配置和备份中，请妥善保管。安装包和原生插件仅使用可信来源；原生插件拥有与 Codey 相同的系统权限。

| 场景 | 需要了解 |
| :--- | :--- |
| **官方账号** | 官方线路需添加账号；默认账号决定客户端登录身份，各线路使用各自账号。 |
| **上下文预算** | 本地路由为支持 400k Token 的官方模型默认使用 400k；上限受服务商容量约束。 |
| **恢复对话与换线** | 恢复对话时沿用原来的模型提供方。要让原生对话使用 Codey 线路，请从原对话创建分支。已使用 Codey 的对话可以在同一对话内换线，兼容性取决于服务商和 Codex 版本。历史无法完整恢复时，由源账号交接；来源不明时，先切回原线路。 |
| **客户端集成** | 页面增强依赖 Codex 版本；Codey 不修改客户端安全开关，集成失败时会在确认清理后尝试原生启动。 |
| **桌面操作** | 在 Codex 插件页安装启用内置 Computer Use 后生效，支持 macOS 与 Windows；macOS 需辅助功能和屏幕录制权限。 |
| **编程规则** | 规则属于可选提示，已有会话在下次压缩后生效。 |
| **更新策略** | 关闭自动检查后仍可手动检查稳定版；实验版可能存在功能或数据兼容问题，启用前请备份重要数据。 |

## 反馈与联系

- 问题与建议请提交 [Issue](https://github.com/SuperGness/codey/issues)。
- 集成、再分发或合作请联系 [kimzane9991@gmail.com](mailto:kimzane9991@gmail.com)。
- 实现说明见[开发文档](INTERNAL_DEVELOPMENT.md)。

## 许可与第三方声明

Codey 使用 [AGPL-3.0-only](LICENSE) 许可证，完整的第三方声明见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

<details>
<summary><strong>FastCtx 第三方声明</strong></summary>

    This product includes FastCtx
    (https://github.com/yc-duan/fastctx), Copyright (c) 2026 yc-duan,
    used under the Apache License 2.0.

    FastCtx is redistributed and/or modified here by the maintainer of
    this distribution. Any such change is that maintainer's own work
    and their sole responsibility. It is not endorsed by, not
    supported by, and not attributable to the author of FastCtx, who
    accepts no liability of any kind arising from this distribution or
    from anything built on top of it.

</details>

## 致谢

由 [SuperGness](https://github.com/SuperGness) 创建和维护，感谢 [linuxdo](https://linux.do/) 社区的讨论、分享与反馈。
