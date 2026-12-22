# Windows x64 Tauri RDP 集成探针

在仓库外的独占源码副本根目录用独立 PowerShell 执行。先冻结 src、src-tauri、crates、scripts（含 test-rdp-ui-loopback 与 rdp-loopback）、项目配置和已安装的 node_modules，核对输入摘要。执行期间不要同步工作区变动。需要已备好的 Windows x64 工具链、Python 3.13+、Node 24+、项目依赖、离线 Cargo 缓存（含 winpty-rs 的 conpty.lib）、WebView2、可用的硬件 DX12 和本机回环 SDK。

```powershell
. ./scripts/rdp-env.ps1
$env:npm_config_offline='true'
$env:npm_config_update_notifier='false'
$env:TEMP=$env:TMP=$PWD.Path
$env:RDP_TAURI_TMP="D:/rdp-tauri-$([guid]::NewGuid().ToString('N').Substring(0,8))"
$env:CARGO_NET_OFFLINE='true'
$env:GOPROXY=$env:GOSUMDB='off'
$env:GOTOOLCHAIN='local'
node scripts/test-rdp-tauri.mjs --fresh --overlap --require-native
```

默认在 D 盘创建全新的 rdp-tauri-* 目录。建议用 RDP_TAURI_TMP 指定尚不存在、仓库外、无空格的短路径。RDP_UI_WASM 和 RDP_UI_SDK 可指定只读 Wasm 和测试 SDK。把 RDP_TAURI_TMP 设为之前的探针目录后，--rebuild 重打包前端和宿主，--run 直接复用已编译宿主。两者都复用之前的 Rust 快照。首次切换到多窗口后端时要使用新的 Rust 快照，核对窗口注册和观察点。除下文 AT-12 配对外，每轮复用只读的回环 build.py 编译一次产品 Go/cgo helper 和测试 peer，两个 peer 各有独立进程、端口、临时证书和口令。

本批首次运行需要包含新像素记录和 `repaint_probe` 的宿主。上一轮宿主和追踪保留用于复核历史，当前回归先用 `--fresh`，同批、同观察模式的归还轮再用 `--run`。从 [Windows 回归入口](../rdp-acceptance/README.md#windows-x64-回归入口待验) 执行时，先核对共同基线和 Wasm 三项输入，配对及归还共用该批的 `rdp-tauri-cycle`。单独运行时同样核对冻结输入、Wasm 源及实际 `dist/rdp-wasm`。

## 双会话验收

默认场景在分屏结束后移出第一会话，由独立窗口主动归还。追加 `--overlap` 后，第二会话保持主窗原生绑定，由主窗收回第一会话。独立窗取得控制权和销毁后，第二路测试 peer 各发送一次真实的 32×32 画面变化，验证同一绑定交付完整的 128×128 增量块并收到唯一 Helper ACK。关闭原生的画布对照轮通过 `RdpScreen.refresh()` 请求刷新，由画布 ACK 验证新的完整帧和 epoch。两个场景分别运行，各自新建会话。

```powershell
node scripts/test-rdp-tauri.mjs --run --require-native
node scripts/test-rdp-tauri/replay.mjs "$env:RDP_TAURI_TMP/session-<并存Trace编号>.json"
node scripts/test-rdp-tauri/replay.mjs "$env:RDP_TAURI_TMP/session-<归还Trace编号>.json"
```

普通归还与并存收回各用自己的 Trace 编号。仅回放时，在独占目录放入同版 `replay.mjs`、`verify.mjs` 和 JSON 副本，运行 `node replay.mjs session-<Trace编号>.json` 即可，无需 SDK、构建或启动宿主。回放按 NATIVE 的绑定 ID 查 BIND 中的 peer 和窗口。独立窗取事件 68 的首帧序号，允许之前的绑定未出帧就被移除。第二会话在并存模式取阶段 21–22、23–18 的呈现，普通模式取 17–18 的呈现。

2026-12-21 的 `D:/rdp-tauri-00529192/` 使用隐藏无焦点窗口，严格原生并存场景增量重建宿主，普通场景复用。沿用 `placedPath` 修复前的文件代码。原回放误取空绑定 5，在第 41 行报错。修复后 `session-GzCldU.json` 关联 12 帧、拒绝 26 项，`session-IdLIpL.json` 关联 11 帧、拒绝 22 项。数量取决于场景及两路帧号是否碰撞。

先验证原始事件，再在内存中改动窗口、ACK、来源检查和登录次数，检查验证器拒绝错误记录。只要 guest 报告 nativeWindow 为 true，验证器就要求原生链路，即使未指定 --require-native。指定 --require-native 时缺少该能力直接失败。旧版仅主窗后端使用归档 JSON 回放，当前宿主按双参数 window_event 编译。

## 严格原生光标协商（待统一验收）

在上述离线环境另选全新的独占 RDP_TAURI_TMP。用同一冻结源码、专用非 SSPI SDK 和已安装的依赖。严格模式隐含 `--require-native`，主窗与独立窗都必须完成 DX12 协商。编译期同时启用页面观察和临时 Rust 副本观察，复用宿主时保持开关一致。普通模式和严格模式使用不同构建目录。

```powershell
node scripts/test-rdp-tauri.mjs --fresh --overlap --require-cursor
node scripts/test-rdp-tauri.mjs --run --require-cursor
node scripts/test-rdp-tauri/replay.mjs "$env:RDP_TAURI_TMP/session-<并存Trace编号>.json" --require-cursor
node scripts/test-rdp-tauri/replay.mjs "$env:RDP_TAURI_TMP/session-<归还Trace编号>.json" --require-cursor
```

严格记录回放需要同版 replay.mjs、verify.mjs、cursor-verify.mjs 和 cursor-replay.mjs。记录中的 requireCursor 会自动启用检查，显式传参还拒绝普通或旧版记录。旧版两文件回放方式继续可用。负例仅在通过原始记录后改动内存中的数字事件，覆盖漏协商、首布局带扩展、缺 null、乱序、跨窗或跨会话、错误代次和 revision、越权预览、销毁后迟到、像素、错误隐藏、额外帧和 ACK。

- C_CALL 只记录当前授权布局的 peer、窗口、控制代次、revision、原始键分类和焦点位。分类 0 为旧九字段，1 为附加 cursorVersion=1 和显式 pointer=null，2 为异常。临时命令参数只读原始 JSON，保留产品反序列化和权限检查。C_LAYOUT 在几何提交处记录绑定、窗口实例、控制代次、桌面 epoch、revision、版本和指针存在位。
- C_PRESENT 关联原生帧与实际发出的协商版本。C_FENCE 在光标绘制完成且生产端复核绑定后记录窗口实例、绑定、控制代次、epoch、revision 和隐藏位。C_DROP 表示绑定退役，随后还要看到 REMOVE 和窗口场景释放。C_REFRESH 标记实际写往对应 Helper 的刷新或共享绑定命令。
- JS 100 为观察器启动。其余三位码的十位是 peer，个位是控制代次。百位 1、7 分别记录真实完整和增量 nativePresented，2 只接受精确三字段且 hideLocal=false 的 nativeCursor，3、4 标出 220 ms 静止区间，5 为未获权预览，6 为脱离原生路径的无像素画布光标。999 仅报告违规编号。身份只在内存比对，不写入 SID、控制凭据、用户路径、光标内容或消息原文。
- 原有预览、交接、显式刷新、遮挡恢复所需的帧与 ACK 仍逐条核对。自扩展布局至静止区间结束，禁止该会话额外刷新、画面、ACK 或切换，允许先前完整帧的管道 ACK 在静止区间开始前落盘。并存收回时只允许阶段 22 后、独立窗退权前已有的 handover 撤面通知 65。普通归还由独立窗先解绑。

宿主继续隐藏且不可聚焦。只观察窗口焦点、页面焦点和本地隐藏属性，不注入光标下行、不改变焦点判定、不产生系统输入。这里验证的是无焦点时的空指针协商与保持本地指针可见，不能替代有焦点的真实移动、热点、像素绘制及实际显隐验收。

## AT-12 单独关闭原生再恢复（待统一验收）

集中验收时可把这组作为严格光标并存场景的首次构建，恢复轮就是严格并存验收。使用本文开头的独占冻结源码和离线环境，**以第一条 Node 命令替换原来的首次构建**。不要先在同一目录执行其他 `--fresh`。冻结期间不更新源码、已安装依赖、专用非 SSPI SDK 或 Wasm。只使用新目录，以下示例中的跟踪编号取自对应阶段的 `Trace` 输出。

```powershell
$env:RDP_TAURI_TMP="D:/rdp-tauri-$([guid]::NewGuid().ToString('N').Substring(0,8))"
node scripts/test-rdp-tauri.mjs --fresh --overlap --require-cursor --native-cycle
if ($LASTEXITCODE) { throw 'AT-12 native cycle failed' }
$off="$env:RDP_TAURI_TMP/session-<关闭编号>.json"
$on="$env:RDP_TAURI_TMP/session-<恢复编号>.json"
node scripts/test-rdp-tauri/feature-replay.mjs $off $on
if ($LASTEXITCODE) { throw 'AT-12 pair replay failed' }
node scripts/test-rdp-tauri/replay.mjs $on --require-cursor
if ($LASTEXITCODE) { throw 'Strict overlap replay failed' }
node scripts/test-rdp-tauri.mjs --run --require-cursor
if ($LASTEXITCODE) { throw 'Strict return failed' }
node scripts/test-rdp-tauri/replay.mjs "$env:RDP_TAURI_TMP/session-<归还编号>.json" --require-cursor
if ($LASTEXITCODE) { throw 'Strict return replay failed' }
```

- **构建边界**　`--native-cycle` 仅接受新建模式、`--overlap` 和 `--require-cursor` 组合，拒绝 `--run` 或 `--rebuild` 启动配对。页面的 `VITE_RDP_PROBE_CURSOR` 在打包时固化，Rust 的 `PROBE_CURSOR` 观察点在编译前加入临时副本。`--require-cursor` 同时选择运行时严格断言，隐含 `--require-native`。`--run` 无法补装观察点，`--rebuild` 也不刷新 Rust 源快照，严禁跨普通、严格模式或版本混用。`--overlap` 是运行场景，`--require-native` 是验收要求。
- **运行隔离**　[配对入口](./feature-cycle.mjs)只构建一次回环 Helper、peer 和私有依赖。两轮串行启动不同的隐藏、不可聚焦宿主进程，各自使用独立的临时数据库、WebView 配置、合成身份、证书及双 peer。关闭轮只在宿主的最小环境中加入 `ASHELL_RDP_NATIVE=0`。恢复轮新建环境，不传该变量。没有改写 capabilities、握手、窗口焦点或系统输入。每轮结束检查两个 peer 退出、交换区、Helper 临时目录与租约，移除运行目录。两轮后删除临时回环构建副本，保留宿主、前端和两份 JSON。额外的普通归还轮复用同一严格宿主和前端，按原流程重编 Helper、peer。
- **关闭轮**　[独立断言](./feature-verify.mjs)要求两个窗口的真实能力仅列 `canvas2d`、无 `nativeWindow` 字段，同时保留连接、交接、文件、文本和动态分辨率能力（JS 29）。画布实际后端仍按上下文判断。JS 30、31 是两路完整帧在页面发送 ACK 时的画布类型和序号，35 是发出的刷新请求，38、39 是刷新前后的完整帧序号。关联二进制头、实际画布、WebSocket ACK、C_REFRESH 和对应 Helper 的唯一 ACK。主窗首次及收回后、独立窗接管后、第二会话在移窗和收回后都要刷新到更新的 epoch 和序号。预览时两窗可收到同一帧，不能重复给 Helper 确认。拒绝原生绑定、呈现、光标反馈、焦点和输入事件。画布上下文与 ACK 不能证明可见屏幕像素。
- **恢复轮**　直接执行现有严格原生、双窗并存和光标验证。仅恢复能力声明或降级到画布都会失败。配对检查同一运行编号、不同会话、环境、退出与清理记录，逐项比较宿主、Cargo 清单及锁文件、前端入口和整个 dist、观察源码、验证器、SDK 清单及配置、Helper、peer 和运行库 SHA-256。只记录摘要和数字事件，不保存登录参数。
- **回放**　[配对回放](./feature-replay.mjs)先核验原始两份记录，再在内存构造混批、摘要变化、未移除变量、残留、错误能力、原生泄漏、缺帧、错路 ACK、缺刷新、交接和恢复降级等反例。使用同版 `feature-replay.mjs`、`feature-verify.mjs`、`verify.mjs`、`cursor-verify.mjs`。恢复轮另跑原有严格回放及全部光标反例。关闭记录只能用于配对回放。任何失败均保留已有证据，不能以另一轮成功覆盖。

本组尚无运行证据。可见窗口、真实焦点、系统指针、正式 SSPI、干净安装及其他平台另验。

## 隔离和观察范围

- build.py 在外部副本重定向配置路径。host.rs 单独初始化数据库、桌面 Router 和 Tauri 窗口，桌面 API 走 127.0.0.1 随机端口 HTTP/WS。页面使用内置应用来源。正式 native 注册、指令、来源限制、会话和渲染逻辑保持不变。
- 创建时窗口不可见、不可聚焦。确认 DWM cloak 后才调用 SW_SHOWNOACTIVATE。屏幕不截图，不移动系统鼠标。独立窗口仅替换默认可见的创建步骤。所有交互由页面内脚本完成，证书匹配后才点击仅信任一次。
- observe.py 在快照中插入固定字段的事件，bundle.mjs 在 Vue 输入处理处只读记录状态。页面观察真实 WebSocket，二进制帧只记录代次和序号。输入检查使用 DOM 滚轮事件，窗口无焦点时只能证明门控状态、未发输入和恢复呈现。
- 会话数据仅保存在本轮 session-* 私有目录，退出后清理该目录，保留构建缓存和同名 JSON 证据。失败时检查最后一个 JS 阶段和对应 Rust 事件。

## 冷构建记录

2026-12-21 的[严格原生冷构建](../../docs/rdp-acceptance.md#win-01--at-03-严格原生冷构建2026-12-21)使用独占执行副本和不存在的目标目录。冷建范围为前端打包、Rust 探针、Go Helper 和 C peer，沿用已安装前端依赖、离线 Cargo 包、预编译 Wasm 和非 SSPI 专用 SDK。首次构建即通过，无需续编。并存 `6xzUof` 关联 12 帧、拒绝 26 项，归还 `FIkjbE` 关联 11 帧、拒绝 22 项。该批包含 `placedPath` 修复，文件抽屉只测遮挡和恢复。

## 证据

独立窗口的 `JS 2 84 1 1` 表示 nativeWindow 和 handover 已开启。`JS 2 83 1 1` 表示实际窗口标签、规范 URL 和 attach 的 viewId 一致。只记录匹配结果。事件 60 记录完整预览帧的画布类型与序号，62 是 WebSocket ACK，61 是控制权状态及是否有新令牌。旧后端归档中的 `DENIED 1` 仅用于验证当时的来源限制。

窗口 3 使用合法格式的标签和含多余参数的 URL，无会话。要求 SOURCE_LAYOUT 和 SOURCE_DETACH 后销毁。合法独立窗口先完成画布预览 ACK，收到授权后再关联新的 DX12 完整帧及 Helper ACK。用随机会话请求布局应产生 UNAUTHORIZED。仅替换当前视图 ID，要求 VIEW_LAYOUT、VIEW_DETACH，随后事件 67、68 之间须在同一绑定通过真实 repaint 验证增量像素和 ACK。PANE 记录绑定和 WindowKey 序号，SCENE_GONE 记录销毁时该窗口对应的合成场景已消失。证据 JSON 的 `sha256` 字段可核对实际宿主、前端入口、插桩后原生源码、Helper 和 peer。

BIND 依次为绑定编号、peer 编号、窗口编号和宽高。Rust 根据 Session 对应的本机测试端口识别 peer，WebView 根据证书事件识别连接。端口不进入记录。LOGIN 核对每个 helper 只登录一次。阶段 20 至 23 依次为移出、接管后更新画面、收回、销毁后更新画面。事件 63 记录第二会话前后帧号。

verify.mjs 核对 SHARED → COMMIT → FENCE → NATIVE、对应管道 ACK 和 WebView 收到的 nativePresented。前三个数字为绑定 ID、代次、序号。COLORS 在 GPU 上传前检查完整图的 61,440 个像素，PATCH 检查 16,384 个增量像素。屏幕可见像素另验。ACK 第一列区分主会话和第二会话。BIND、RESIZE 使用物理像素，REMOVE 记录合成树移除。第 7、8、16 阶段只调整几何，要求原绑定保留、尺寸稳定、输入门控正确、无新增桌面帧、ACK 或刷新。可选 `nativePresented.payload.perf` 只检查字段和数值有效性。

JS 第一列 1 为主窗口，2 为独立窗口。阶段 6 为首次连接，7 为窗口缩放，8、17、18、16 为分屏和恢复，9、10 为菜单，11、15 为文件抽屉，12 为交接及交回，13、14 为断开及卸载。事件 78、79 为二进制帧，90、96 为原生通知，81 为独立画布上下文和 ACK 序号（1 Canvas 2D，2 WebGL2，3 WebGPU），93、94 为无遮盖和遮盖下的焦点与发送计数，95 为遮挡位及实际输入开关，99 为失败阶段。
