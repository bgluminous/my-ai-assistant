# OpenCode 接入与验证

本应用统计官方工作区的模型总用量，覆盖所有成员、设备与服务账户，
不收集第三方 Provider 调用。
按[官方角色说明](https://opencode.ai/docs/console/workspaces/)，
Member 只可查看本人数据，因此工作区归档要求 Owner 或 Admin 授权；
成员账户仍可查看自己的套餐额度，但不会把个人记录标成工作区总量。
身份由官方服务地址和工作区 ID 确定，重复授权更新同一账户。
核对日期：2026-11-10。Console 管理接口并非稳定的公共计费 API，
解析失败会保留已知缓存并明确提示，不把未知字段作为零用量。

## 套餐与独立授权

[官方 Go 说明](https://opencode.ai/docs/console/go/)列出的月费为：
Go $10，Go Plus $40，Go Teams 每成员 $20。Teams 使用接口返回的成员数计算，
未提供人数时月费保持未知。Console 按量余额单列，不与套餐额度混合。

应用通过官方设备码流程创建独立会话，使用 `client_id=opencode-cli`：

| 操作 | 请求 | 主要字段 |
| --- | --- | --- |
| 开始 | `POST /console/auth/device/code` | supports_org_scope=true；设备码、授权地址、轮询间隔、期限 |
| 轮询 | `POST /console/auth/device/token` | 设备码 grant；处理 pending、slow_down、拒绝和超时 |
| 续期 | 同上 | refresh_token grant；access_token、refresh_token、expires_in、org_id |
| 身份 | `GET /console/api/orgs/current` | org.id、org.name、userId、hasGoSubscription |
| 用户 | `GET /console/api/user` | id 用作客户端的 accountID，email 用作账户说明 |

设备码与令牌不发给前端；前端只收到授权地址、用户码、尝试 ID 和脱敏账户视图。
设备码接口的授权地址可能是 `/console/device?...` 相对路径，
应用先补全官方域名，再校验 HTTPS 来源并打开浏览器。
每个账户的续期串行化，多账户互不阻塞。取消与完成竞争时，取消后的响应不能保存账户。
身份查询重试复用已换取的凭据，不重复兑换一次性设备码。

授权保存为 `opencodeAuth` 加密副本，账户 `token` 字段仅保存工作区 ID。
加密沿用项目本机存储机制，不构成对可执行程序逆向的防护；分享备份前应设置备份密码。
请求固定发送到官方 HTTPS 主机，沿用应用代理配置，不跟随 OAuth 重定向。

## 套餐与账户接口

| 请求 | 读取口径 |
| --- | --- |
| `GET /console/api/go/status` | product、memberCount、access.startsAt / endsAt、续费状态 |
| `GET /zen/go/v1/usage` | usage.rolling / weekly / monthly：percent、resetsAt、status |
| `GET /console/api/billing/status` | balanceMicroCents、availableMicroCents、billingMode |

Console 请求使用 Bearer 和 `x-org-id`；额度请求使用 `x-opencode-org-id`。
额度窗口属于当前授权成员，不把多个成员的百分比相加。余额按整个工作区的口径读取。
MicroCents 是美元的亿分之一，十进制字符串在 Rust 端解析后换算；
零余额与负余额都有效，缺失或格式错误不按零处理。

三个读取项分别保留状态、错误与上次成功时间：无订阅、无权限、授权失效、
网络或解析失败分别处理。显式无订阅清除旧套餐周期与旧额度，单纯失败保留旧值。

## 请求明细与本地归档

主来源为 `GET /console/api/request-logs`，参数为 category=inference、
since / until（毫秒）、limit=100 和 cursor。响应包含 items、nextCursor、until、
retentionDays；2026-11-10 验证返回的保留期为 30 天。

2026-12-24 使用同一工作区和固定时间范围实测，limit=100 连续两页各返回 100 条，
记录 ID 无重复。101、200、500、1000 均返回 HTTP 400，因此每页保持 100 条。
分页和对账复用 HTTP 连接池，代理配置改变后重建。工作区和授权头逐次设置。

只接纳 provider=opencode 且 product 为 standard、go、go-plus 或 go-teams 的推理记录。
归档仅保存记录及请求 ID、请求时间、模型、产品、Token 分项与子项、
官方记录成本，不保存提示词、请求头、响应头、位置、成员或服务账户详情。
未提供模型名的失败记录使用 unknown，避免一条失败请求阻断整页同步。

工作区在每次联网同步时决定查询范围，同一轮只执行其中一种。所有范围都受
服务端保留期限制，不清除旧归档。补查跟随同步触发，应用关闭时不单独运行。

- 首次同步、手动重同步、升级后缺少补查进度或恢复归档时，拉取近 30 天。
  距上次完整复查满 24 小时后，下次同步也会复查近 30 天。
- 距上次成功补查或完整复查满 6 小时后，从该次截止时间前 48 小时补到现在。
  期间的普通增量不会移动补查起点。
- 其他增量从上次成功同步的截止时间前 30 分钟拉到现在，覆盖离线期间。
  更早的迟到记录会在补查或完整复查时修正，需立即核对时可手动重同步。

工作区按本地记录的时间分布切分大区间。首次没有分布信息时，近两天按
6 小时分段，更早的记录按周分段。所有工作区合计最多并发 4 个明细请求。
每段独立翻页，首尾都包含边界毫秒。SQLite 按工作区和记录 ID 去重，每页落盘。
每段遇到 409 可从该段起点重新请求一次。重复游标、翻页期间截止时间改变、
内部段上界缩短或中途失败都会中止本轮。只有所有段全部成功，才在同一事务中
更新覆盖区间、同步水位和补查进度。最末段按服务端实际确认的截止时间推进。

手动刷新期间，已安排全量的工作区跳过账户状态刷新触发的增量预取。
跨窗口同时查询同一工作区时，等待中的增量请求可复用全量同步结果，
各自按查询范围读取归档。同步失败时共享错误，后续新请求可立即重试。
增量同步不能替代手动全量，只读查询不触发联网。

输入不包含缓存读取和写入；输出包含 reasoning，不能再累加 reasoningTokens。
请求日志的 cacheWriteTokens 作为缓存写入总数，cacheWrite1hTokens 不重复累加。
汇总接口的 totalCacheWrite5mTokens 与 totalCacheWrite1hTokens 是互斥分项，需相加。
等价费用按现有价格表计算，未收录模型保留 Token 并显示未定价。

图表使用请求 startedAt 按本机时区分小时、日、周、月，范围端点为毫秒。
首次补齐之前、长期离线跨过服务端保留期产生的缺口保持可见；
全量备份携带全部归档和覆盖区间。恢复时按工作区和记录 ID 去重。
若本机已有该请求，备份只补齐缺失的输出用时和首 Token 延迟，包括超过 30 天的记录。
OpenCode 归档以整批事务恢复，写入失败不改变原有归档。若账户和设置已应用，
界面会提示部分恢复完成、已恢复数量和失败原因，可重试导入同一备份。
CLI 与数据库路径也随全量备份恢复；旧备份缺少路径时回到自动检测。
原生授权正在启动或尚未结束时，手动修改路径和备份导入都会被拒绝；
请先完成或成功取消授权再重试。备份被拒绝时，不写入任何账户、设置或归档。

### 模型输出速度与首 Token 延迟

工作区按模型统计成功的流式推理请求。优先使用最后一个与第一个输出 Token
的时间差。缺少首末时间戳时，用请求总时长减去首 Token 延迟估算输出用时。
总时长优先取有效的请求起止时间差，再使用日志的 `durationMs`。两种算法都只扣一次等待。
平均速度用有效请求的输出 Token 之和除以输出总秒数，输出已含推理 Token。
输出用时为零或缺失时，仍可凭有效首 Token 延迟参与 P50。

`opencode_usage_fetch` 的 `agg.modelPerformance` 按模型返回输出 Token、输出毫秒数、
有效和估算请求数，以及首 Token 延迟的毫秒频数。多选工作区时先合并频数再求中位数。
升级后首次同步补抓近 30 天，完整分页成功后恢复增量同步。旧备份和已过保留期的记录
可继续查看用量，新备份一并保存已有计时。

### 查看逐笔账单

在用量页选中单个 OpenCode 账户，或在「各来源账单」表中点击账单按钮。
弹窗按模型筛选，按请求时间倒序展示。CSV 包含全部匹配记录和完整请求 ID。
「官方记录成本」取自工作区日志，等价费用按当前价格表计算。缺失金额显示「—」，
导出时留空。输出中的推理与缓存写入中的 1h 分项均已计入所属总数。

桌面命令接受必填的本机 OpenCode 账户 ID，仅访问该账户对应的工作区归档。
起止为可空的 Unix 毫秒，按闭区间读取，省略端点表示该端不限时间。

```js
await invoke("opencode_usage_events", { accountId: "acc-demo", start: 1000, end: 2000 })
```

返回形态如下。时间均为毫秒，`total` 是工作区归档总条数，`events` 只含范围内的记录。
`syncedAt` 为最近完整同步水位，0 表示尚未完成首次同步。`coverageStart` 和
`pendingSince` 分别为最早覆盖和待同步的起点，未知或无待同步时对应字段为 null。
历史缺口按起止时间表示。请求 ID、计价键、官方成本或等价费用缺失时返回 null。

```json
{
  "events": [{
    "timestampMs": 1500, "requestId": "req-demo", "product": "go", "model": "example",
    "displayModel": "example", "pricedAs": null, "inputTokens": 10, "outputTokens": 20,
    "cacheReadTokens": 30, "cacheWriteTokens": 40, "totalTokens": 100,
    "reasoningTokens": 5, "cacheWrite1hTokens": 12, "reportedCostUsd": 0, "equivalentUsd": null
  }],
  "total": 1, "syncedAt": 2000, "coverageStart": 1200,
  "coverageGaps": [{"start": 1000, "end": 1199}], "pendingSince": null
}
```

账户不存在、类型不符和起止倒置分别返回 `not_found`、`not_opencode_account`、
`invalid_range`。打开失败、查询失败或记录损坏会报告归档错误。归档文件尚未建立时，
返回空记录和零水位，弹窗提示首次同步。查看明细只读取本机现有归档。

## 成本与官方汇总核对

[官方费用说明](https://opencode.ai/docs/console/api/inference)区分
billing_source、list_cost、allowance 和 cost；推理响应的 cost 语义不能直接套给管理日志。
已验证 Go 请求日志仍有正数 cost，归档继续保留该官方记录成本，
不会把它或余额差值推算为钱包实扣。用量汇总和图表展示按官方 API 价折算的等价费用，
单账户与合并视图均不展示记录成本或实扣统计。

手动全量同步成功后，先返回归档统计，再在后台核对最近一个完整 UTC 日。
单工作区视图会显示核对进度。核对期间仍可读明细、切换工作区或再次刷新。
增量和定期补查沿用已有结果，不额外请求汇总。

同一工作区同时只运行一个核对任务。连续刷新时只保留最新待核对批次。
核对期间不持有工作区同步锁，完成后重新检查账户归属和批次。
结果写入本地后，通过 `opencode-usage-changed` 通知当前窗口和托盘。
事件携带账户 ID、工作区 ID 和 `reconciliation`，其中 `checkId` 用于区分批次。
页面只更新核对说明，保留明细和原同步时间。核对失败时显示暂不可用，
不改变明细同步的成功状态。删除账户或恢复归档会作废旧核对。

后台核对使用以下工作区级接口。

| 请求 | 用途 |
| --- | --- |
| `/console/api/usage/summary?from=YYYY-MM-DD&to=YYYY-MM-DD` | 工作区汇总，Token 分项为十进制字符串 |
| `/console/api/usage/models` | 按 page / pageSize 分页，使用 pageInfo.pageCount；只比较官方模型 |
| `/console/api/usage/cost-by-day` | 同一日期范围加 bucket=hour，核对汇总与小时 Token |

模型汇总中的官方 Provider 为 opencode 或 opencode-go；核对不传 userId 或
serviceAccountId，不把成员切片拼成工作区总量。汇总可能存在延迟，
有差异时标注核对日期与结果，不覆盖明细、填补缺口或据此推算扣费。

2026-11-10 的授权只读核对中，同一完整 UTC 日的明细与汇总 Token 总量一致，
明细包含的失败请求使请求条数不同。Go 日志仍出现正数记录成本，
因此请求计数和费用都不能直接套用汇总或钱包扣费口径。

## V2 本机适配

依据[官方凭据说明](https://opencode.ai/docs/cli/providers/)和
[官方 API 参考](https://opencode.ai/docs/api)，写入只使用原生凭据 API：

| 功能 | 方式 |
| --- | --- |
| 版本与路径 | `opencode --version`、`opencode debug paths db` |
| 本机身份导入 | 只读 V2 credential 表的工作区身份，不导入原生 OAuth 会话 |
| 查询与激活 | `GET /api/credential`、`POST /api/credential/{id}/activate` |
| 保存已有授权 | `POST /api/credential`，指定凭据 ID，保存并激活已校验的工作区登录 |
| 查询授权方式 | `GET /api/integration/opencode`，检查 `methods` 中的 `oauth` 类型和 `device` 标识 |
| 原生授权 | `POST /api/integration/opencode/connect/oauth`，methodID=device |
| 轮询与取消 | 同一路径加 attemptID，分别使用 get / delete |

添加弹窗先选择本机导入或新增 OAuth 授权，两种方式都可填写备注。
本机导入先读取工作区列表，确认后仅导入所选项；每个工作区需要本应用自己的独立授权。
手填备注随账户保存，刷新套餐和用量时不会覆盖；留空时优先使用邮箱，
邮箱尚未获取时回退到工作区名称。清空已有备注可恢复自动命名。
账户读取异常统一通过状态列的感叹号悬停查看，包含失败字段与缓存时间，
不再额外占用用量摘要或余额下方的行。

切换时按工作区查找本机登录，恢复备份后也会重新查找。

1. 已有本机登录时直接激活，保留客户端自己的会话。
2. 本机没有登录而助手已获授权时，使用助手现有的续期策略，核对工作区、成员和账户身份。
   核对通过后，由官方凭据接口将该会话保存到所选客户端。请求结果不明时，
   通过预先生成的凭据 ID、工作区和活动登录确认结果，避免重复创建。
   校验失败会返回错误，不自动使用浏览器当前登录的账号。
3. 两边都没有授权时才发起原生授权。助手最多等待 30 秒，期间只重试授权方式查询，
   确认设备授权可用后再发起一次授权。授权完成后核对工作区，选错时恢复原登录。

首次保存后，助手和客户端各持有该会话的凭据。普通用量刷新只更新助手的加密副本。
删除助手账户不会注销客户端登录。需要注销时，请在 OpenCode 中管理本机登录。

配置分别支持 CLI、Desktop 及两端已有数据库的绝对路径，留空使用自动检测。
在「设置 → 客户端 → OpenCode V2」点击「自动搜索」可查找桌面版和独立 CLI。
Windows 支持 `opencode-desktop.exe` 和 `OpenCode.exe`。桌面版会自动关联
同目录的 `opencode-cli.exe` 或 `resources` 内的 CLI。只装桌面版时独立 CLI 栏可留空。

Windows 的「全盘搜索」仅在手动点击后运行。搜索先检查所有本地固定盘的根目录，
再逐层检查子目录，跳过不可访问的目录和重解析点。搜索不会运行候选程序。
浮层显示当前盘符、层级、已扫描的目录数和两类程序的查找结果。
找到一类立即填入对应路径，找齐两类或遍历结束后停止。
点击「取消搜索」或按 Esc 可停止扫描并保留已填入的路径。返回设置后点「完成」保存。

点击「仅 CLI」「仅 Desktop」或「两端一起」即开始切换，后端只处理对应的客户端。
只有选中 Desktop 才关闭和启动桌面应用，未选端的路径错误不会阻止所选端切换。
两端都选时，同一数据库只激活一次，不同本地数据库分别执行并汇总结果。
两端若共用数据库，单端切换也可能影响另一端后续读取的登录；切换弹窗会说明。
写入通过指定数据库的短期原生服务执行，避免默认后台服务连接到另一份数据库。
服务仅监听回环地址，使用随机密码，授权等待期间保留，结束或退出应用时清理。
不直接修改凭据数据库，也不扩展到 WSL、SSH 或远程服务。
原生 API 的 `data` 返回包装在后端统一解析，激活后回读目标库确认工作区。
CLI 调用使用参数数组、有界输出和超时，不执行拼接的 shell 命令。
原生接口返回的完整凭据只在后端内存中过滤，不进入前端、审计日志或归档。

## 定向验证

以下测试不构建完整 Tauri 应用，也不操作真实客户端登录：

```powershell
cargo test --manifest-path scripts/opencode-tests/Cargo.toml --offline
node --experimental-vm-modules --test scripts/test-opencode-cache.mjs scripts/test-codex-refresh.mjs
node --experimental-vm-modules --test scripts/test-subscription-pricing.mjs
node --experimental-vm-modules --test scripts/test-account-interactions.mjs scripts/test-i18n.mjs
```

Rust 测试复用生产解析、归档、OAuth 与客户端适配模块，只替换 IPC、设置与网络 / CLI 传输。
覆盖加密绑定、独立续期并发、取消与超时、三档套餐、纯按量、单项权限失败、
分页重复和中断、分段边界与并发上限、迟到记录补查和重启恢复、官方调用过滤、
时区边界、覆盖缺口及备份往返。
客户端夹具使用隔离 SQLite，验证直接激活、首次保存、响应丢失、原生授权和失败回滚。
JavaScript 测试覆盖月费、等价费用展示、按账户缓存、恢复失效和跨窗口刷新。

在运行中的应用验证 Desktop 时，先确认原登录，选择一个已在助手授权、
尚无本机登录的工作区。核对首次切换和往返切换的活动工作区、登录条数及重启结果。
上述隔离测试不覆盖真实浏览器交互和客户端重启。
