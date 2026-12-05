[English](guide.md) | **简体中文** · [项目首页](../README.zh-CN.md)

# 使用与开发指南

## 安装

从 [GitHub Releases](https://github.com/bgluminous/my-ai-assistant/releases)
下载适合操作系统的安装包。Linux x86_64 版以 Ubuntu 22.04 为构建基线。

| Linux 包格式 | 安装方法 |
| --- | --- |
| AppImage | 放在可写目录，使用 `chmod +x` 赋予执行权限，在支持 FUSE 的桌面上打开。 |
| deb | 在 Ubuntu 或 Debian 上执行 `sudo apt install ./my-ai-assistant_<版本>_amd64.deb`。 |
| RPM | 在 Fedora 上执行 `sudo dnf install ./my-ai-assistant-<版本>-1.x86_64.rpm`。 |

三种包都可在「关于 → 检查更新」中升级。应用会验证同格式更新包的签名，
deb 和 RPM 还需确认系统授权。失败时可以重试或打开发布页手动安装。
Windows 和 macOS 安装包未做系统代码签名。
Windows 需要 [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/)。
macOS 用户请将应用从 DMG 拖入可写的「应用程序」目录，以便后续更新。

安装版可在「关于」中查看更新日志并升级，自动检查可在「设置」关闭。
Windows 便携版请从 Releases 下载新版。

## 界面语言

在「设置 → 通用 → 界面语言」选择「跟随系统」「简体中文」或「English」。
新安装和升级后默认按系统首选语言顺序匹配，都不匹配时使用英语。主窗口和托盘即时切换。
全量备份包含语言偏好，导入旧备份时沿用本机选择。

PNG 快照、CSV 表头和可读日期跟随当前语言。CSV 列顺序、毫秒时间戳和数值格式固定，
按列名读取 CSV 的脚本请使用对应语言的表头。审计详情和版本日志保留原文。

### 修改译文或添加语言

在「设置 → 通用」点击「打开语言包文件夹」。从 `templates` 内对应版本的目录选一份内置 JSON，
复制到 `locales` 根目录。修改已有语言时使用原文件名和语言代码。添加其他语言时，以语言代码
命名文件，`locale` 填写相同代码，`name` 填写选项显示名。例如保存以下内容为
`fr.json`，重启应用即可选择「Français」。

```json
{
  "locale": "fr",
  "name": "Français",
  "messages": { "tray.quit": "Quitter", "time.minutesAgo": "il y a {0} min" }
}
```

可以只填写需要修改的条目，保留条目键和 `{0}` 等占位符。缺项沿用该语言的内置译文，
新增语言的缺项使用英语。参考副本按应用版本存放。

## 账户管理

点击「账户管理」右上角的 **＋**，选择服务并添加账户。每行显示套餐、额度和上次刷新时间。
拖动左侧手柄即可调整主窗口与托盘中的账户顺序。

| 服务            | 添加方式                                      | 用量统计来源                                       |
| --------------- | --------------------------------------------- | -------------------------------------------------- |
| Cursor          | 本机登录或 `WorkosCursorSessionToken`         | 按账户归档的用量事件和实扣明细                     |
| ChatGPT / Codex | 本机登录、Token、`auth.json` 文件或粘贴 JSON  | Codex 会话日志，默认在 `~/.codex/sessions`         |
| Claude          | 浏览器 OAuth 授权、本机登录或 Token           | Claude Code 会话日志，默认在 `~/.claude/projects`  |
| OpenCode        | 导入 V2 客户端的工作区，或单独进行 OAuth 授权 | 整个工作区的官方请求记录，需要 Owner 或 Admin 权限 |

导入或粘贴 ChatGPT 的 `auth.json` 时，至少需要 `tokens.access_token`。
点击行内切换按钮可更换本机登录。Cursor 会启动客户端。GPT / Codex、Claude 和 OpenCode
可选「仅 CLI」「仅 Desktop」或「两端一起」。已有 CLI 会话会继续运行。
切换 Desktop 时请先保存工作。两端共用凭据时，另一端下次读取登录信息也可能使用新账户。
切换成功后，结果弹窗会在 3 秒后自动关闭。

首次切换 Claude Desktop 账户时，按提示开始绑定，并在官方客户端登录所选账户。
完成或取消绑定时，应用会恢复绑定前的登录。如果绑定中断，请先保存 Claude Desktop 中的工作，
再从该账户的编辑窗口或切换窗口点击「恢复原登录」。恢复时会关闭 Claude Desktop。

可手动刷新单个或全部账户，也可在「设置」设定刷新周期，或为某个账户单独指定周期。
ChatGPT、Claude 和 OpenCode 支持按账户关闭 Token 自动续期。
OpenCode 的套餐、授权及历史覆盖范围见[接入说明](opencode-integration.md)。

## 用量统计

在「用量统计」选择一个或多个来源，按日、周、月、全部或自定义日期查看趋势。
图表可按模型、来源，以及输入、输出、缓存读写拆分。

- **ChatGPT 设备**可单选、多选，也能和其他来源一起查看。选择「ChatGPT · 全部设备」
  可查看所有设备。多台所选设备采集到同一条用量时，图表和账单将它计入「多设备共有」一次。
- 模型明细中的「首 Token 延迟 P50」是所选日期和设备上，该模型及档位有效回合的中位数。
  单位为秒。悬停可查看同一批回合的平均延迟和有效回合数。
  每轮先扣除首 Token 前有计时记录的上下文压缩，重叠时段只扣一次。
  旧记录在保留原始日志的设备重新扫描后可补算，修正值会随性能样本同步。
  「平均输出速度」的上行估算模型生成推理、正文和工具调用参数的速度，按响应的首末输出
  事件计时。下行用最终回复的正文 Token 总数除以正文输出总秒数。工具执行和请求间等待
  都排除在外。悬停各行可查看有效样本数，缺少计时的行显示「—」。
- ChatGPT 用量按模型区分标准、Fast 和 Ultrafast。首次扫描会从本机 Codex 日志补齐历史档位。
  采样日志到达前使用线程默认档位，之后按请求的实际采样重新计价。无法确认档位的用量按标准价折算。
  设备和同步服务端都支持采样同步时，已上传的历史用量也会在各设备上重新计价。
- **等价费用**按每百万 Token 的模型 API 单价折算。套餐倍数用所选期间的等价费用除以
  已知套餐的完整月费之和。未定价模型仍计入 Token 总数。
- **原始账单**可查看 Cursor 的逐笔实扣或 OpenCode 的官方记录成本，按模型筛选并导出 CSV。
  OpenCode Go 套餐的实际扣款请以官方钱包流水为准。单个 Cursor 账户还可导出 PNG 用量快照。
  为 Cursor 账户开启「不记录 API 额度用量」会清除本机已有的匹配事件，并过滤后续同步。
- **价格表**可在窗口右上角查看、在线更新或手动改价。自定义单价优先于在线表和内置表。
  默认单价采用美元标准档，长上下文、分时价格及多模态附加费用的覆盖范围见
  [内置价格表](../src-tauri/resources/pricing.default.json)。

### Linux 本机客户端

在「设置」中自动检测，或填写桌面可执行文件、AppImage 的绝对路径。
CLI 若安装在桌面会话的 PATH 之外，可单独指定。客户端数据遵循 XDG 目录和各自的配置。

Cursor 和 Claude Desktop 为每个账户使用独立的本机配置。首次切换时，
请在打开的官方客户端登录所选账户，再回到助手确认。取消会重新打开此前运行的配置。
这些桌面配置保留在当前设备。Codex 使用其配置的凭据存储，
选择 Secret Service 时请先解锁桌面密钥环，再导入或切换账户。Linux 后台登录监测只检查文件存储。
OpenCode V2 通过官方 CLI 授权所选工作区。

## 托盘

Linux 使用托盘菜单中的「账户面板」「显示主窗口」和「退出」。
桌面没有托盘时，静默启动会显示主窗口，关闭主窗口即可退出。
Windows 和 macOS 可单击托盘图标查看额度、切换账户，或在「总览」查看当天用量。
在顶部切换「总览」「账户」或选择统计日。总览并排显示总 Token 和等价费用，
下方按小时、模型和来源列出用量。模型明细将 Token 与费用各自排名前五的模型列出，
其余合并为「其他」。
底部可刷新数据或打开主窗口。同步时，更新时间的位置显示当前动作与计数，悬停可查看详情。
双击托盘图标也可返回主窗口。
关闭主窗口后，定时刷新会在托盘继续运行。要结束程序，请在托盘菜单选择「退出」。

## 配置与数据

- **本机存储。** Windows 数据目录为 `%USERPROFILE%\.xilore\myaiassistant\`，
  Linux 和 macOS 为 `~/.xilore/myaiassistant/`。`settings.json` 保存账户及设置。
  Cursor 和 Claude 的 Token 为明文，ChatGPT 的完整 Auth 和 OpenCode 独立授权使用内置密钥加密。
  请像保管登录凭据一样保管该目录、账户导出和备份文件。
- **GPT 用量库升级。** 首次打开新版时，已有旧库的设备须先完成存储优化。
  静默启动时，打开主窗口或点击托盘即可进入向导。
  完成页会显示新旧库大小及节省的空间。[界面示例](screenshots/storage-upgrade.png)
  「另存为历史并优化」可将升级前的整个数据目录保存为普通 ZIP，包含账户凭据。
  如需回退，请退出应用，另存当前目录，再将 ZIP 解压到原数据目录并使用旧版打开。
  历史恢复点为导出时刻。
- **备份与恢复。** 在「设置」导出全量备份时可设置密码。导入时按身份合并账户并应用备份中的设置。
  删除 Cursor 账户时默认保留统计，这些记录和 OpenCode 归档都随全量备份迁移。
  在用 Cursor 账户的历史可刷新重建。
  删除 OpenCode 账户会一并删除本机归档。Claude Desktop 登录绑定仅保存在当前机器。
- **GPT 跨设备同步。** 默认仅在本机统计。在「设置」的「GPT 用量同步」中填写自己的 HTTPS
  服务器和同步密钥，测试连接后点击「完成」。同步内容包括模型、档位、时间、Token 数和记录标识。
  双方支持性能同步时也会传输首 Token 延迟和正文输出耗时。支持模型输出速度同步的服务
  还会接收每次响应的输出 Token 数和估算耗时。服务器可读取这些明细。
  自建服务所需的接口说明可在该页点击「复制提示词」获取。

  - 统计页的筛选项使用整行。超过两行时，点击「统计对象」下的加号和数量可展开其余项目，
    已选项始终可见。启用同步后，刷新按钮旁显示同步状态。空闲时显示「同步就绪」或「已同步」。
    同步时，按钮显示阶段，旁边显示当前动作和计数。将鼠标移到状态按钮上可查看完整进度
    和最近成功时间。指针可以移入卡片，移开即收起。键盘可用 Tab 聚焦、Esc 收起，
    触屏可轻点按钮查看详情。
    轨道依次经过本机采集、整理入库、跨设备同步和完成。
    同步设置和托盘也显示这条轨道。上传、下载或重新连接时，轨道停在跨设备同步。
    上传显示已确认条数，下载在每页保存后更新。服务器提供总量时显示已处理数和总数，
    旧服务器显示已保存条数和页数。过滤本机用量时，已处理变更数包含跳过的记录，
    已下载条数只统计实际收到的用量记录。托盘在同步成功五秒后收起进度提示。

  - 同步账户被停用时，自动同步会暂停。请管理员重新启用账户，再到「用量统计」点击「刷新」。
  - 密钥重置后，在使用该同步账户的每台设备上填入管理员提供的新密钥，测试连接并点击「完成」。
    服务端会保留原有的用量历史。
- **网络与审计。** 账户查询访问对应服务商，默认价格表和应用更新来自 GitHub，
  代理连接测试使用 `inf.xil.to`。可在系统代理、直连和自定义 HTTP / SOCKS 代理之间切换。
  「审计日志」可查找刷新失败、账户切换和数据导出记录。

## 构建与发布

前端位于 `src/`，Tauri 2 的 Rust 后端位于 `src-tauri/`。
从源码运行需要 Node.js 20.19+ 和 Rust。Windows 需安装 Visual Studio Build Tools 的
「使用 C++ 的桌面开发」组件和 Windows SDK。macOS 需先执行 `xcode-select --install`。

在 Ubuntu 22.04 x86_64 上构建 Linux 版前，先安装桌面和打包依赖。

```bash
sudo apt install build-essential pkg-config libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
  librsvg2-dev libdbus-1-dev libssl-dev libxdo-dev patchelf file rpm xdg-utils
```

```bash
npm install
npm run tauri dev
```

`npm run tauri build` 构建当前平台的安装包。Windows 也可用 `npm run release:windows`
将安装包和便携版整理到 `release/`。该脚本成功后默认清理 `src-tauri/target`，
保留构建缓存等选项见[打包脚本](../scripts/build-release-windows.ps1)。

推送 `Release-X.Y.Z` 分支会正式发布，手动运行 Actions 仅构建。更新签名需要
`TAURI_SIGNING_PRIVATE_KEY` 和 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`，
正式发布还需 `RELEASE_REGISTRY_TOKEN`。配置与重跑步骤见
[发布工作流](../.github/workflows/release.yml)，各版本的变更见[更新日志](releases)。

## 声明

本项目采用 GNU GPLv3，引用或衍生请注明 BGLuminous 与
[项目出处](https://github.com/bgluminous/my-ai-assistant)。再分发条款见 [LICENSE](../LICENSE)。

本项目独立于各服务商，部分功能依赖非公开接口，字段和可用性可能变化。
请仅查询自己的账户与用量，并遵守相应服务条款。因接口变化、账户限制或条款冲突产生的后果由使用者承担。
