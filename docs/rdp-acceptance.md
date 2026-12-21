# RDP P0 交付与验收记录

2026-12-21 · 对照[规格 §9](./FreeRDP-wgpu.spec.md#9-验收清单)。**部分验证，AT-01 至 AT-12 均未整项通过。**「受限」表示只覆盖部分环境或步骤。「未测」表示没有对应运行证据。下列通过、失败只针对注明的子项。各次记录来自不同快照，不能拼成一次正式包端到端验收。

## 2026-12-21 限定影响回归

**仅 Windows x64、Web（Chrome 159.0.8154.108、Edge 159.0.4402.55）及本地 server 指定范围通过。** 本轮 `qa-d2092301` 使用 127.0.0.1、合成身份、非 SSPI 专用 SDK、无头浏览器或隐藏窗口。真实 Go/cgo Helper 只连受控 peer。合成 IPC 的版本字段不能证明发行组件身份。未验真实远端、用户桌面、macOS、Linux、ARM64、Docker、性能及干净安装。

**基线与复用**　HEAD `5a3c0ed47004cbc680c80d0f330af629fec71a78` 含未提交改动。文档收尾前 `tree.json` 共 739 份（298 份未跟踪），SHA-256 `b83ea96749ea4d227f330f292ed432d6c6613498d48d422bf59cc7ce66db63d6`。冻结 `af-db092ad348f3/baseline.json` SHA-256 `2b60c580ee5e9d903f32fbd2c7b40df66fcc36fd22ae03083e3488d3b5212699`。相对前批 `qa-d11ad797` 仅测试和驱动改 21、增 2。按摘要复用 Wasm、dist、Helper 和四种 peer，重建 UI 路由、代理对照与注入宿主、Tauri 探针。未重测 Go/C 从零编译。见两批 `RESULTS.md`、本轮 `diff.json`、`reuse.json`、`artifacts.json`、`final-verify.log` 和 `final-tree-check.log`。

| 编号 | 本轮通过的子项 | 沿用前批，未重测 | 未验证或未覆盖完整 |
| --- | --- | --- | --- |
| AT-01 | 关联主机创建、读取 | 两构型主机、模型 v14、凭据、备份及协议单测 | 重启后逐项操作、真实协议矩阵 |
| AT-02 | 合成登录、证书记忆与拒绝、回环单次 NLA | — | 正式 SSPI、真实域及账号 |
| AT-03 | 隐藏原生共享帧、双窗与归还 | DX12 会话与离屏读回 | 可见跨屏、4K、真实焦点 |
| AT-04 | 两浏览器 WebGPU、WebGL2、Canvas 2D，丢失降级与恢复，隐藏桌面画布 | renderer、web 单测 | Firefox、Safari |
| AT-05 | 合成输入、黑边、光标、动态尺寸、回环键鼠及中文 | — | 系统输入法、真实焦点与剪贴板 |
| AT-06 | PUT 中移窗与收回、光标交接、隐藏双窗归还 | — | 可见弹窗拦截、全部交接超时场景 |
| AT-07 | 每浏览器回环 5 PUT、2 GET，含中文层级、同名、空文件及含空目录的 9 项 ZIP | 原生上传与另存单测 | 原生选择、拖入、另存交互及远端最终复制 |
| AT-08 | 文本方向、驱动器拒绝、静默通道 | Rust 与 Go/C 文件剪贴板协议专项 | 系统文件剪贴板双向粘贴 |
| AT-09 | 对照与模拟 112、配额、写 ZIP 时取消、中断、异常、清理及重试 | 容量、任务名额、写入中与撤权单测 | 实际磁盘满、真实断网 |
| AT-10 | 双会话同名、控制交接与访问隔离 | Windows 映射只读、受限新建、父目录替换及撤权单测 | 真实文件管理器与独立映射设备互操作 |
| AT-11 | 本地代理、超时内外、进程异常、重启恢复与清理 | 前端类型检查及发布构建 | 独立生产部署、容器 |
| AT-12 | 开关、组件异常、严格原生关闭与恢复、归还及回放 | — | 发行包安装回退、其他协议实连 |

### 两处阻塞与证据

前批 `qa-d11ad797` 整体未通过，原失败和独立诊断保留。本轮两处阻塞均已解除，证书身份校验与刷新次数判据不变。下列路径默认相对本轮批次。

- **隐藏 Tauri**　前批 `tauri/cycle.log` 关闭原生时刷新重复，配对失败。本轮 `refresh.json` 五个操作区间各一次 JS 请求、一次 Helper 刷新、新 epoch 完整帧和唯一 ACK。恢复与归还分别关联 13、11 组帧。见 `tauri/cycle.log`、`tauri/{pair,overlap,return}-replay.log`，依次拒绝 46、69、65 个反例。隐藏窗未观察到未遮挡输入抵达 Helper。
- **Windows 合成 IPC**　前批夹具缺件，代理未到业务断言，双浏览器登录超时。补齐并核验组件清单后，原入口 `ui/{axum,placement}-*.log` 四项通过，每端 placement 四次 PUT、三次落盘、一次冲突、两次交接，无重放。见 `proxy/{run,recovery}.log` 和 `proxy/ops-*/` 下的 `interruption.log`、`cancel.log`、`collision.log`、`feature-flags.log`、`storage.log`。上传及 ZIP 写入后注入 Windows 112，HTTP 400 与任务均报 `RDP_FILE_IO`，原件不变，同会话重试 200。未实际填满磁盘。

**登录计时**　`scripts/test-rdp-ui-login.mjs` 改为分阶段等待。Windows 合成登录的 caps、create HTTP 响应等待上限从通用的 6.5 秒调至 30 秒，后续阶段各自计时。调整仅限测试驱动，产品超时规则不变。`login-timings.json` 记录 4 组观测，从各自观测开始到 HTTP 200，20 次 caps 最长 914 毫秒，18 次 create 最长 677 毫秒。18 次 create 从观测开始到证书或 `ready` 事件最长 777 毫秒。这些数据不代表完整界面流程耗时，也无法确定前批超时的唯一原因。

**核查索引**　`commands.json` 中 156 条受管命令均返回 0，含版本、构建、校验和回放，不能按测试数计。前置白名单漏项被拒及修正见 `batch.log`、`reuse.log`、`prep.log`、`reuse2.log`。本轮 `front/{login-test,node-test}.log` 分别 4/4、270/270，浏览器见 `front/{web,input,cursor,synthetic}-*.log`，真实回环见 `ui/{strict,files,handover,drive-denied,silent}-*.log` 与 `ui/s/observers/{resize,cursor,handover}/*.log`。`smoke/test_{freeze,wasm,unix_peer}.log` 分别跳过 1、1、6 项（符号链接条件不足、Windows 无 Unix peer），跳过不计通过。

**沿用定位**　前批 `rust/{desktop,server}-{rdp,related}.log`、`rust/dx12.log`、`renderer/{renderer,readback}.log`、`web/web.log`、`helper/{go-test,file_clipboard,mapping}.log` 及同名命令记录、`front/{tsc-app,tsc-node,vite,dist-pin}.log`。Go 默认跳过的共享管道 peer 另由 `rust/desktop-shared.log` 驱动通过。

**清理**　`processes.json`、`cleanup.json`、`audit.log` 记录本批进程为零，30 处 UI 证据目录无私有浏览器配置残留，3 个隐藏会话退出码为 0 且已清理，无会话、租约或交换暂存残留。保留证据、产物、副本与缓存。

## 平台与实际路径

本机为 Windows x64。回环目标是仅监听 127.0.0.1 的 FreeRDP 3.35.0 peer，使用自签证书、仅 NLA、合成桌面，按测试授权文本和交换盘。Windows 11 Pro、Windows Server、xrdp 目标与真实许可交换均未测。

| 桌面目标 | 历史结果与证据 | 尚缺的实机验证 |
| --- | --- | --- |
| Windows x64 | 受限。正式 Helper 解压包到证书拒绝。隐藏 Tauri 主窗实测 DX12、分屏和双会话并存，独立窗分批实测 WebGPU 画布和原生呈现 | 双窗可见像素、混合 DPI、MSVC/NSIS 干净安装与登录 |
| Windows ARM64 | 受限。交叉编译原生 ARM64 Helper，PE、传递 DLL、私有模块架构及摘要通过。未执行 ARM64 程序 | 原生 runner、签名、安装、DX12 和连接 |
| macOS Intel | 未测。资源映射检查覆盖 MacOS 和 Frameworks | NSView/Metal、Retina、全屏跨屏、签名公证及安装 |
| macOS Apple Silicon | 未测。与 Intel 分目标配置，未取得本架构运行记录 | 原生 ARM64 包及同上显示、签名和安装检查 |
| Linux x64 | X11 未测，Wayland 未测。deb/rpm 资源映射已检查 | X11 验证 GTK 嵌入和 Vulkan，真实 Wayland 验证画布降级。分别检查私有库与安装 |
| Linux ARM64 | X11 未测，Wayland 未测。资源映射已检查，未运行本架构包 | 同上，不能沿用 x64 结果 |

**当前源码路径（静态核对，未新增验收结果）**。[原生入口](../src-tauri/src/service/rdp/native.rs)按 `desktop` 和目标平台选择实现。`ASHELL_RDP_NATIVE=0` 优先关闭原生渲染。Linux、macOS 的 x64 和 ARM64 还须在桌面进程显式设置 `ASHELL_RDP_UNIX_SHARED=1` 才尝试原生路径，默认使用画布。详见[桌面构建条件](./rdp-build.md)。

| 平台 | 已编码路径 | AT-03 待验边界 |
| --- | --- | --- |
| [Windows](../src-tauri/src/service/rdp/native/win.rs) | DirectComposition / DX12 | x64 旧快照仅主窗原生，后续历史快照覆盖隐藏双窗交接。本轮隐藏双窗光标协商通过，可见像素和 ARM64 实机待验 |
| [macOS](../src-tauri/src/service/rdp/native/macos.rs) | WKWebView 同级 NSView、CAMetalLayer / Metal | Intel 与 Apple Silicon 均待原生编译和实机呈现、Retina 缩放与跨屏验证 |
| [Linux](../src-tauri/src/service/rdp/native/linux.rs) | GTK 3 / X11 / Vulkan。要求 GTK 初始化前成功调用 `XInitThreads`、实际 GDK 后端为 X11、两条连接核实同一本地 X 服务、SHAPE ≥ 1.1 且输入区域为空 | 两架构均待原生编译和实机验证。真实 Wayland 后端仍降级到画布，未实现原生嵌入，降级效果也未实测 |

[独立窗](../src/components/RdpView.vue)先用只读画布预览，确认完整帧并取得控制权后才尝试原生渲染，还需桌面直接交接、`nativeWindow=true` 及 `native-wgpu`。条件不足时由[画布](../src/components/RdpScreen.vue)按 WebGPU、WebGL2、Canvas 2D 尝试，像素重新经过 WebView，性能影响未量化。六目标原生嵌入验收截图仍缺。裁剪、移窗、设备丢失、同会话回退与资源回收须分平台留证，画布结果只计兼容路径。

| Web 或容器 | 实际结果 | 限制 |
| --- | --- | --- |
| Chrome | 受限。Windows x64 本机 WebGPU，真实 peer 回环通过下述浏览器子项 | 本轮另验三种渲染模式及降级恢复，未验正式服务包 |
| Edge | 受限。同环境 WebGPU，真实 peer 回环通过相同子项 | 同上 |
| Firefox | 未测 | 无 WebGPU、WebGL2、Canvas 2D 实机记录 |
| Safari | 未测 | 无对应 macOS 浏览器记录 |
| 独立 Web 归档 | 未测。开发测试运行过 Axum、SQLite、WSS 和 Wasm | 未用解压后的完整 musl 服务包验证代理、超时及大文件 |
| Docker linux/amd64 | 未测。Alpine musl，工作流配置 ubuntu-latest | 本机无可用 Linux Docker 实跑记录 |
| Docker linux/arm64 | 未测。Alpine musl，工作流配置 ubuntu-24.04-arm | 同样未实跑，不能沿用 amd64 结果 |

## 证据索引与复现

未标明盘符的构建目录以 `D:/tools/ashell-rdp-build/` 为根。仅索引，不随文档交付。复现需使用隔离目录及合成数据，环境变量与前置条件见链接。

- **正式包**。[打包与单次拒绝](../scripts/rdp-loopback/packaged.py)对应 `ops-packaged/{build,package,reject}.log`。Go 18 项通过，1 项需 Rust 父进程而跳过。ZIP 解压后验证哈希、依赖闭包、无开发 PATH 启动、原生 SSPI 接口、TLS 和私有 `ossl-modules/legacy.dll`。核验证书后主动拒绝，收到 `RDP_CERTIFICATE_REJECTED`，双方退出并清理。本机不能保证系统认证完全隔离于域服务，未进入 NLA。仅验证 Helper 交付树。ARM64 静态结果见 `ops-runtime/arm.log`。
- **专用 SDK**。[回环步骤与历史排障](./rdp-loopback.md)、[测试入口](../scripts/rdp-loopback/run.py)。`loopback/at02-sdk-verified.log` 记录关闭原生 SSPI 的 SDK 与产品 Helper 完成 NLA、首帧 ACK、键鼠、双向文本、文件及回收，也覆盖拒绝、取消及错误密码。负对照 `at02-baseline-rerun.log` 缺少模块路径，接受证书后连接失败。不能据此判定正式包缺库。
- **浏览器真实回环**。[UI 入口](../scripts/test-rdp-ui.mjs)使用 `node scripts/test-rdp-ui.mjs <rdp-wasm目录> --loopback`，见[断言](../scripts/test-rdp-ui-loopback/flow.mjs)。专用 SDK、真实 Helper、Axum/WSS、Wasm。首个完整帧与 ACK 单独核对，分条绘制完成后逐像素核对 256 × 240 共 61,440 像素。peer 收到键鼠和中文字符，CLIPRDR 双向文本、RDPDR 读入并回写 20 字节。两份 `loopback-desktop.png` 均显示 WebGPU。
  - `ashell-rdp-ui-5Iol85`、`ashell-rdp-ui-eOYOOI` 各有 `loopback-desktop.png`、`loopback-files.png` 和 `downloads/{from-client,from-server}.bin`。四个数据文件 SHA-256 均为 `F7EAF196634C8567E3EB2BEC980E015AA8A748243C4E630DC1BF8392A643C6B7`。
- **合成 IPC**。同一 UI 入口使用 `--axum`。真实 HTTP/WS 和 SQLite，连接进程为合成替身。[传输中交接](../scripts/test-rdp-ui-session.mjs)覆盖 512 KiB 上传、进度重订阅、收回与取消。见 `ashell-rdp-ui-pVyxTA` 的 `14-transferring.png`、`15-progress.png`、`16-reclaimed.png`、`17-canceled.png`。未用真实 peer 验证传输中移窗。
- **Rust 与 DX12**。`loopback/at02-rust-desktop.log` 46 项、`at02-rust-server.log` 42 项通过。含证书信任、会话隔离及[裸 DirectComposition 交换链与局部上传](../src-tauri/src/service/rdp/native/win.rs)、[跨进程共享帧](../src-tauri/src/service/rdp/tests/windows/shared.rs)。后者使用合成像素、真实共享内存和 ACK。这两项早期组件测试未覆盖 Tauri 主窗。后续窗口实测单独列在下方。
- **构建与 CI**。[依赖、锁定版本和打包命令](./rdp-build.md)、[构建脚本](../scripts/rdp-build.py)、[暂存检查](../scripts/rdp-stage.py)。Go 1.25.1 + cgo、FreeRDP/WinPR 3.35.0、Windows OpenSSL 4.1.1-3、其他平台 3.5.6、Rust 1.100.1、wgpu 24.0.5、wasm-bindgen 0.2.130。UI 复现用 Node 24。`ops-ci-check/{node,layout,container}.log` 分别记录 51、2、3 项通过，后两者仅测资源映射和脚本断言。[普通 CI](../.github/workflows/ci.yml)、[桌面打包](../.github/workflows/build.yml)、[双架构 Docker](../.github/workflows/docker.yml)已接入，本阶段未执行远程工作流。

## 集中待验清单

AT-07/08/09/10/12 的桌面文件前置条件与分平台核对项见[同版集中待验](./rdp-desktop-files.md#同版集中待验)。[额外目录映射](./rdp-desktop-files.md#额外目录映射)已整合 v1 只读与 [v2 受限新建](./rdp-desktop-files.md#受限新建文件)。交换盘结果不覆盖独立映射设备，三平台两架构仍须分项实测。

以下保留集中回归前的复现计划及历史条件，实际复用和结果见[限定影响回归](#2026-12-21-限定影响回归)。按[离线冻结入口](../scripts/rdp-acceptance/README.md)在仓库外冻结含未提交改动的同一份源码、锁文件和已安装依赖，独立保存基线摘要，核对外部离线资源。每类宿主用独占副本、私有离线缓存和目标目录，限制并行。只用 127.0.0.1、合成身份与专用非 SSPI SDK。逐轮记录输入及产物摘要、命令、日志、退出码和回收结果，保留失败。测试适配或注入产生的差异另存清单。

| 待验组 | 集中入口与复用范围 | 判定要点 |
| --- | --- | --- |
| AT-07 / AT-09 / AT-12 代理 | 一次 [build.ps1](../scripts/rdp-proxy-test/build.ps1)，不传 `-Previous`。用新构建名和独立保存的 `fixture.json` SHA-256 作为两个参数，依次交给 [interruption.py](../scripts/rdp-proxy-test/interruption.py)、[snapshot-cancel.py](../scripts/rdp-proxy-test/snapshot-cancel.py)、[feature-flags.py](../scripts/rdp-proxy-test/feature-flags.py) 和 [storage-fault.py](../scripts/rdp-proxy-test/storage-fault.py) 的 `control` 模式 | 同一未注入宿主，每次另建私有运行副本。中断五项、写 ZIP 时取消、无故障对照、总开关与文件开关、缺 Helper / 模块及恢复已在本轮合成环境验证。无头不得宣告原生，检查非 RDP 只读路由，不推断其他协议连接正常 |
| AT-09 磁盘不足与错误分类修复 | 从上述对照清单用 [storage-fault-build.py](../scripts/rdp-proxy-test/storage-fault-build.py) 单独构建注入版。仅将新编号与新摘要交给 `storage-fault.py fault`。见[代理记录](./rdp-web-proxy.md) | 历史 `ops-storage-control-8bfbej8p/storage.log` 仅无注入对照。注入版 `ops-proxy-c0344aa8/build.log` 在 winpty 定位阶段失败。启动环境修正、上传及 ZIP 写入后模拟 Windows 112、错误分类修复在本轮合成环境通过。HTTP 400 消息前缀和 GET 任务都应为 `RDP_FILE_IO`，不得误报 `RDP_TRANSFER_INTERRUPTED`。核对无半成品、同名与源文件完好、同会话重试及清理。模拟不代表真实磁盘满 |
| AT-04 至 AT-07、AT-09 浏览器 | 同一冻结源码与 Wasm，按[浏览器复现入口](./rdp-loopback.md#集中复现入口)分开跑中英文同名、真实文件、光标和交接 | 核对语言、浏览器、内容、登录数、控制权和帧/ACK。合成 IPC、真实回环和原生呈现分栏保存 |
| AT-03 至 AT-06、AT-12 桌面 | [原生会话测试](../src-tauri/src/service/rdp/tests/cursor.rs) 的 `rdp_dx12_` 组及[离屏读回](../crates/rdp-renderer/src/readback.rs) 的 `dx12_offscreen` 需显式选取忽略项。另核对[前端协商用例](../src/utils/__tests__/rdp-native-cursor.test.mjs)。按[配对步骤](../scripts/test-rdp-tauri/README.md#at-12-单独关闭原生再恢复待统一验收)先 `--fresh --overlap --require-cursor --native-cycle`，同一目录再 `--run --require-cursor` | AT-12 配对、严格光标双窗并存与普通归还在本轮隐藏环境通过。关闭和恢复共用宿主、前端、Helper 与 peer。原计划归还时重编 Helper、peer，本轮按摘要复用。可见像素和焦点输入另验 |

**外部条件受阻。** 本机隔离范围不具备正式 SSPI 登录与真实目标、六平台干净安装、跨屏可见交互、macOS / Linux 显示环境、ARM64 实机、Safari 及双架构容器验收条件。独立 Web 包和 Firefox 仍未测。各平台缺口见[平台表](#平台与实际路径)，本轮不安排外部操作。

### AT-12 隐藏桌面原生开关

**本轮隐藏窗口通过，见[配对及反例](#两处阻塞与证据)。** Windows x64 仅用 DWM 隐藏无焦点 Tauri 宿主和专用非 SSPI 双 peer。先用 [--native-cycle](../scripts/test-rdp-tauri.mjs) 在首个宿主进程单独设置 `ASHELL_RDP_NATIVE=0`。主窗和独立窗不得宣告 `native-wgpu` 或 `nativeWindow`，不得绑定、呈现原生帧或发送原生光标反馈。要求真实画布上下文、完整帧、刷新和两层 ACK，核对第二会话在移窗及收回后仍可刷新。第二个宿主进程不传该变量，必须通过既有严格双窗 DX12 和[光标协商断言](../scripts/test-rdp-tauri/cursor-verify.mjs)。

按顺序对关闭与恢复两份 JSON 执行[配对回放与反例](../scripts/test-rdp-tauri/feature-replay.mjs)，核对运行编号、产物摘要、进程和清理记录。对恢复与普通归还两份 JSON 分别执行 [replay.mjs](../scripts/test-rdp-tauri/replay.mjs) 并加 `--require-cursor`。该选项在首次构建时同时启用前端与 Rust 观察点，运行时要求严格原生，回放时拒绝普通证据。旧版 `--require-native` 结果不能替代这组验收。完整命令见[探针说明](../scripts/test-rdp-tauri/README.md#at-12-单独关闭原生再恢复待统一验收)。

## 原生光标版本边界

| 快照 | 可追溯证据 | 结论 |
| --- | --- | --- |
| `native-cursor-b41f02d7`，协商改动前 | `sources.sha256`、`synced.sha256`、`evidence.sha256`。早期 `warm.log` 编译 cc 失败，`initial-desktop.log`、`desktop.log` 记录 winpty 要求 NuGet。后续 `desktop2.log` 70 通过、6 忽略，`server2.log` 67 通过、2 忽略 | 后续运行结果不代表首次冷建成功。该版已有布局版本字段，尚不能证明新版完整帧后发出协商通知 |
| 同一旧版的硬件子项 | `dx12.log` 单独运行 3 项通过，含交换链、双窗三面板和光标会话，记录 2 个画面 ACK、3 个光标栅栏、基帧 1 到增量 2。`readback.log` 另跑 1 项，AMD Radeon 集显 DX12，2 倍缩放，中心及四角共 5 个热点各比对 64 像素 | 验证离屏纹理和会话栅栏。没有读取可见 Tauri 窗口像素，不能与浏览器回环拼成原生端到端结果 |
| `native-version-5e14ad83`，协商改动后 | `synced.sha256` 的 `native.rs` 摘要前缀为 `5DD12D88`，前版为 `48726952`。`static.log` 记录 rustfmt、4 个探针锚点、差异空白、5 个文件同步及摘要核对，预热取消 | **仅静态检查。** [Rust 协商](../src-tauri/src/service/rdp/native/cursor.rs)与[前端响应](../src/utils/rdpNativeCursor.ts)当时待整合验证。核对完整帧后通告 `cursorVersion=1`、后续布局确认、旧端缺字段、错误版本及过期 epoch、失焦清除和交接后重新协商 |

## Windows 主窗与独立窗口（AT-03、AT-04、AT-06）

### WIN-01 / AT-03 严格原生冷构建（2026-12-21）

历史 Windows x64 本机子项通过，AT-03 仍受限。基线 `5a3c0ed47004cbc680c80d0f330af629fec71a78` 含当时未提交内容，以 `D:/wb4qeyuj/` 下的冻结清单为准。冻结后未同步其他角色改动。只读副本在 `src/`，执行副本在 `run/`。两轮后再次校验 529 个源码及配置输入。构建目录的 `files.rs` 含完成上传时返回 `placedPath` 的代码，`native/win.rs` 按 WindowKey 管理独立场景。未在此探针验证实际文件重名上传。

| 输入或产物 | SHA-256 |
| --- | --- |
| `source.sha256`（529 项） | `0a25af56b693eca2432f04d6214398ea028f7c72dea7dab6446e6bcba607cc7f` |
| `deps.sha256`（23,698 项已安装前端依赖） | `1fb72a2250467f7b76506d6ce4aa671ae126e54546631cfc6e1b057e5d5b47f4` |
| `wasm.sha256`（预备的 JS 与 Wasm） | `fbbeaadaaa92b8a2db46ee8e7500058a4ff079efebce03992db3ebb32f5da19d` |
| 两轮 `rdp-probe.exe` | `28edb2f095541d3b9f2ffaabbdf0c910f42e5dc67fafe54cce23e10527eb5bd2` |

按[冷构建步骤](../scripts/test-rdp-tauri/README.md#双会话验收)使用全新 `D:/rdp-tauri-b4qeyuj/`，新建 target 和私有 Cargo 缓存，离线复制索引、包及 winpty-rs 1.0.8 所需的 ConPTY 输入。首次 Cargo dev 编译 20 分 08 秒，仅隔离配置有未使用导入 `anyhow` 警告。第二轮复用同一宿主与前端，两轮各自重编 Helper、peer。Node 24.11.1、Python 3.14.2、Rust/Cargo 1.100.1（x86_64-pc-windows-gnu）、GCC 16.2.0、Go 1.25.1、FreeRDP 3.35.0 合成回环 SDK，关闭原生 SSPI 和 Kerberos。启动进程使用 4 个逻辑处理器、低于正常优先级，Cargo 脚本仍为 `-j 6`。

| 日志（D:/wb4qeyuj/） | 跟踪（D:/rdp-tauri-b4qeyuj/） | 结果 |
| --- | --- | --- |
| `overlap.log`、`replay-overlap.log` | `session-6xzUof.json` | 冷建并存收回，12 帧，26 项反例全部拒绝。第二会话绑定 4 在独立窗接管和销毁后分别呈现 3/3、4/4。独立窗绑定 5 未出帧，绑定 6 呈现序号 13、14 |
| `return.log`、`replay-return.log` | `session-FIkjbE.json` | 普通归还，11 帧，22 项反例全部拒绝。独立窗绑定 9 呈现序号 19、20 |

两轮均为 `requireNative=true`，每个 peer 各登录一次。三个探针窗口均有 CLOAK 和 DESTROY，两原生场景均已释放。宿主与回放退出码均为 0。会话目录及本次探针、Helper、peer 进程残留均为 0，保留独占构建目录及证据。复核见 `tools.log`、`status.log`、`check.log` 和 `process-count.log`。DWM 隐藏且无焦点，未观察到解除遮挡后输入抵达管道。未验证可见像素、真实焦点、跨屏 DPI、正式 SSPI、实际远端、系统剪贴板、安装包及其他平台。

### 历史双窗原生复测（增量重建）

`D:/rdp-tauri-00529192/` 的 Windows x64 宿主沿用 `placedPath` 修复前的文件代码。两次均要求原生，窗口隐藏且无焦点，两个 peer 各登录一次。未证明可见像素、焦点输入或新版文件路径。此次仅离线回放 JSON 副本，宿主结果来自已有日志。

| 日志与记录 | 宿主结果 | 回放结果 |
| --- | --- | --- |
| `resume-overlap.log`、`session-GzCldU.json` | 增量重建 31.27 秒，并存收回 PASS，12 帧。第二会话保持绑定 4，独立窗绑定 5 未出帧即移除，绑定 6 呈现序号 10、11 | 26 项反例均拒绝 |
| `resume-return.log`、`session-IdLIpL.json` | 复用宿主，普通归还 PASS，11 帧。独立窗空绑定 8 换成 9，呈现序号 17、18 | 22 项反例均拒绝 |

原回放第 41 行误认首个绑定必有帧。修复后按实际呈现选取反例，覆盖错窗、跨会话 ACK、重复像素、提交和栅栏缺失、授权、错误视图及资源泄漏。验证器未改。两份副本分别执行 `node replay.mjs session-GzCldU.json` 和 `node replay.mjs session-IdLIpL.json`，详见[回放步骤](../scripts/test-rdp-tauri/README.md)。

### 历史记录（仅主窗原生）

[隐藏窗口探针](../scripts/test-rdp-tauri/README.md)使用 AShell 0.12.1 **仅主窗原生**的 Rust 快照。Windows x64 实际 WebView2、Vue、回环 HTTP/WS、隔离 Axum 与 SQLite、产品 Helper 和两个一次性 peer。窗口由 DWM 隐藏且不可聚焦。日志在 `D:/rdp-tauri-klshxoml/`。

| 记录 | 操作和结果 |
| --- | --- |
| `session-1YPqao.json` | 分屏后结束第二会话，再移出第一会话，由独立窗主动归还。主窗共关联 9 帧。独立窗 WebGPU 预览 ACK 16，接管后新帧 ACK 19 |
| `session-yBR84y.json` | 保持第二会话原生绑定，移出第一会话，由主窗收回并销毁独立窗。主窗共关联 10 帧。独立窗 WebGPU 预览 ACK 8，接管后新帧 ACK 11。每个 peer 仅登录一次 |
| `session-BDdAhV.json`、`require-guest.log` | 强制原生负例。宿主正常退出，但缺少 `nativeWindow=true`，验收命令退出码 1。**独立窗原生未通过** |
| `replay-yBR84y.log` | [原记录回放](../scripts/test-rdp-tauri/replay.mjs)在内存中做 11 项负向检查，拦截错窗、漏 ACK、重复 ACK、跨会话 ACK、同序号错配、重登和强制原生时的画布回退 |

[验证器](../scripts/test-rdp-tauri/verify.mjs)按绑定编号、peer 和实际窗口关联共享帧、DirectComposition 提交、wgpu DX12 GPU 完成、一次管道 ACK 和对应 WebView 的 `nativePresented`。两个 peer 都出现过 `epoch=2, seq=2`。并存场景中，第二会话保持绑定 4，移窗前、独立窗持有控制权期间、销毁后分别确认了 `2/2`、`3/3`、`4/4`，收到对应 ACK 2、3、4。第一会话回到主窗后在绑定 5 恢复原生帧。独立窗原生布局负向调用被拒绝（`DENIED 1`）。

还核对了窗口缩放、菜单和文件抽屉遮挡时解绑与停止输入、移除遮挡后恢复提交。61,440 个测试色点在 GPU 上传前检查。未采集屏幕像素，不能由 GPU 完成推断肉眼可见效果。隐藏窗没有焦点，未证明有焦点时输入到达远端。该旧版的强制原生失败保留作对照。

首次运行[探针入口](../scripts/test-rdp-tauri.mjs)时，按[前置条件](../scripts/test-rdp-tauri/README.md)指定尚不存在的独占目录。复用同版 Rust 快照时，将 `RDP_TAURI_TMP` 设为自己已生成的专属探针目录，并将首条 Node 命令的参数改为 `--rebuild --overlap`。后续命令沿用同一目录。回放文件名替换为对应场景输出的 Trace 编号。旧版仅主窗后端用归档回放。

~~~powershell
. ./scripts/rdp-env.ps1
$env:RDP_TAURI_TMP = "D:/rdp-tauri-$([guid]::NewGuid().ToString('N').Substring(0,8))"
node scripts/test-rdp-tauri.mjs --overlap
node scripts/test-rdp-tauri.mjs --run
node scripts/test-rdp-tauri/replay.mjs "$env:RDP_TAURI_TMP/session-<Trace编号>.json"
# 双窗原生后端要求通过
node scripts/test-rdp-tauri.mjs --run --overlap --require-native
~~~

## 浏览器通道协商与文件验收

[INP-01 动态分辨率](./rdp-loopback.md#inp-01-浏览器动态分辨率回环2026-12-21)另批 `inp01-ui-d827_yrt/resume-{chrome,edge}.log` 均完成 256×240 → 320×252 → 256×240 和三轮输入增量。初次 winpty 构建失败，后续续编完成。

### 三组真实协商、两组合成 IPC

`D:/rdp-neg-1797796078283/` 下的五份 Chrome 日志均记录 PASS。使用真实 Vue、Wasm、HTTPS/WSS、Rust 路由和临时数据库。下表按**驱动器、文本、动态分辨率**顺序列出会话 WSS 状态。HTTP 能力只描述本地支持。复现时在[UI 入口](../scripts/test-rdp-ui.mjs)命令 `node scripts/test-rdp-ui.mjs <rdp-wasm目录> <参数>` 中使用下表参数。先加载 `scripts/rdp-env.ps1`，设置仓库外专属 `RDP_UI_TMP`、离线 Cargo 缓存和配套运行库。省略模式会走模拟 API。

| 日志及参数 | 观察结果 |
| --- | --- |
| `loop1.log` · `--loopback` | 产品 Helper 与真实 peer 分步协商，最终 `allowed / allowed / allowed`。首个完整帧序号和 ACK 均为 1，最终核对 61,440 个像素、键鼠、中文、双向文本和 20 B 文件。peer 收到一次 320 × 240 DISP 请求，未证明远端完成改屏 |
| `deny1.log` · `--loopback --drive-denied --en` | `denied / allowed / unknown`。驱动器拒绝，文本仍获准，无分辨率请求 |
| `silent1.log` · `--loopback --silent` | `unknown / negotiating / unknown`。静默期间未误报拒绝，无分辨率请求 |
| `ax1.log` · `--axum --en`、`ax2.log` · `--axum` | 合成 IPC，分别覆盖英文、中文。每轮 7 条流，交接代次 2 至 7。核对部分状态合并、文本拒绝解除、WSS 恢复、方向授权、证书缺日期仍询问、变更拦截及有效记忆由 Rust 判断 |

两组 Axum 测试中，上传进度从 131,072 B 经 262,144 B 到 524,288 B，反向上传在 262,144 B 取消。拒绝驱动器后仍可取回已有 5 B 文件、重试 442 B ZIP 并保留运行中下载。中途变更策略及文件传输中交接由合成 IPC 驱动，未用真实 Windows 服务器复现。

### AT-07 文件与同名路径

| 范围与复现入口 | 证据和边界 |
| --- | --- |
| 浏览器基础回环 `--loopback` | 上述 `loop1.log` 验证 20 B 经浏览器、交换区和真实 RDPDR 往返。早期两浏览器文件摘要见证据索引 |
| [独立 RDPDR 分段](../scripts/rdp-loopback/files.py) · `python -B -u scripts/rdp-loopback/files.py` | `at07-fjrqv7sv/files.log` 记录 peer 从上传区读取 5 个文件，另取独立源向下载区写入 5 个。每向分别为 20、0、257、4,099、8,388,731 B，覆盖空文件、中文多层路径和不同目录同名文件。大文件读 129 块另加一次 EOF，写 129 块。按各自源逐字节及 SHA-256 核对，双方退出 0。此段不经过浏览器 |
| [另批浏览器文件回环](./rdp-loopback.md) · `--loopback --files` | `at07-ui-c4a76f/chrome2.log`、`edge.log` 分别记录 Chrome 中文、Edge 英文。每轮 5 次 PUT、2 次 GET、7 个唯一完成任务，核对 10 个 RDPDR 文件。下载普通文件和 8,394,115 B ZIP（9 个成员，含空目录）。该快照早于本轮临时目录回收及独立窗口改动 |
| [中英文同目录冲突与交接](./rdp-loopback.md#同名文件与交接) | `ui-collision-7ae523/{zh,en}.log` 各 4 PUT、3 放置、1 冲突、2 次交接，无重放。均为 Chrome 与合成 IPC。另批 `files.log` 为 Chrome 真实 RDPDR 不同目录同名 |

浏览器上传任务完成表示文件已放入交换区。远端是否读完以 peer 的完成事件和内容比对为准。回写后另验浏览器落盘。详细摘要、首次 Chrome 握手超时及重跑条件见[回环文档](./rdp-loopback.md)。

### AT-09 传输中断与写入中取消

**同一历史构建，合成 IPC。** `ops-proxy-9afeba05/build.log` 记录 dev 构建 13 分 37 秒。此次重新核对原构建与以下四个证据目录的 `fixture.json`，五份 SHA-256 均为 `87de2a98b637c81b09a0dc7489903cce1ea8e0c84afa9848be83e81e6ef73dbc`。仅证明清单一致。分层断言与旧版中断记录见[代理验收](./rdp-web-proxy.md#写入中取消)。

- `ops-interruption-hh02tr9d/interruption.log` 五项通过。PUT 已写 1 MiB 后仅断 HTTP，任务失败并报 `RDP_TRANSFER_INTERRUPTED`，同会话重试成功。主动关会话、合成 Helper 退出 73 两项在途 PUT 均返回 409，关闭后查询 403，无法观察任务终态。普通文件及已生成 ZIP 的 GET 各读 64 KiB 后断开，Rust 均进展到 1,703,936 B 后失败并可重试。小文件对照客户端只读 64 KiB，后端已完成 128 KiB，不能以客户端中止推断后端失败。
- `ops-snapshot-cancel-{ngv1702n,2quzsgwm,zvpwwd2i}/cancel.log` 三次独立运行。先观察私有 ZIP 增长，再从同会话找到 `running / snapshot` 任务。DELETE 前长度依次为 2,229,172、2,032,513、2,360,295 B，原 POST 结束后分别为 3,017,586、4,788,710、3,411,156 B，均小于源数据 29,360,128 B。DELETE 返回取消，原 POST 与后续内容 GET 均 409，私有目录恢复，源文件未变。各轮同一 Helper 重试得到 29,386,776 B ZIP，224 个文件 CRC 和 SHA-256 均匹配。三轮与五项中断均记录交换区、租约及临时目录清零。

上述写入中取消与已生成 ZIP 的 GET 中断分别计证。没有实测物理断网、真实 Helper 崩溃、磁盘耗尽或当前整合版。

## AT 分项

下表保留早期分项证据与实机缺口，本轮增量见[限定影响回归](#2026-12-21-限定影响回归)。

| 编号 | 结果与已覆盖范围 | 剩余验收条件 |
| --- | --- | --- |
| AT-01 | 受限。Rust 主机生命周期、协议边界、备份不携带本机信任 | UI 新建、编辑、复制、旧备份、重启、删除及 SSH、Telnet、串口、本地终端、SFTP 回归 |
| AT-02 | 受限。正式包仅拒绝。专用 SDK 登录与负例，Rust 父进程验证记住、变更及失败不留信任 | 正式 SSPI 与目标机全流程，核对无降级、循环登录及敏感日志 |
| AT-03 | 受限。Windows x64 隐藏主窗 DX12、分屏、缩放、菜单和抽屉遮挡后恢复。另有布局版本、DPI、裁剪单测 | 六目标可见窗口验证，含最小化、跨屏、4K、设置、穿透、黑边和卡键。可见窗口的[原生光标协商](#原生光标版本边界)及独立窗画面待测 |
| AT-04 | 受限。Chrome、Edge WebGPU 像素，另批[浏览器光标回环](./rdp-loopback.md#浏览器光标与交接)，Windows 独立窗 WebGPU 画布接管，旧帧与代次单测 | 四浏览器及桌面兼容路径逐一核验可用组合、尺寸变化、上下文丢失和恢复画面，见[渲染测试](../scripts/test-rdp-web.mjs) |
| AT-05 | 受限。中文字符、扫描码、鼠标按放、双向文本及授权撤销测试 | 中文组合与远端输入法、组合键、拖出、失焦和系统剪贴板拒绝 |
| AT-06 | 受限。真实双会话移窗、归还、收回及销毁，另一会话持续原生呈现。浏览器另测单登录光标交接，合成 IPC 另测传输交接，单测覆盖弹窗拦截和超时 | 真实远端传输时移窗、收回、关闭及失败恢复，验证单登录、单控制端、无重复任务 |
| AT-07 | 受限。基础 20 B 往返、独立 RDPDR 双向各 5 文件、另批 Chrome 和 Edge 文件夹上传及 ZIP 取回。合成 IPC 另验中英文同目录冲突 | 真实目标用户复制到最终位置、真实 RDPDR 同目录重名冲突、空目录上传、桌面取回与其他平台 |
| AT-08 | 受限。真实 peer 覆盖正常、拒绝驱动器及静默，UI 区分协商状态。历史版本拒绝文件剪贴板，双向复制未测 | [当前代码](./rdp-desktop-files.md#平台方向与暂存边界)均待实机验证。用 Windows 资源管理器、本机 X11 文件管理器与 macOS Finder 验双向粘贴。Finder 入向另验原生确认、默认取消及条件不足时单向提示。分别禁用两通道及同时禁用，核对通道状态、界面与文本权限 |
| AT-09 | 受限。限额、写入中、快照变化、拒绝驱动器后取回，以及[合成 IPC 中断五项与写 ZIP 中取消三次](#at-09-传输中断与写入中取消) | 真实环境的磁盘满、断网、断开、进程异常及取消，验证半成品不可下载和源文件保留。核对断开前提示、取消断开和确认丢弃，另验 Finder 失焦、失权、超时与 `changeCount` 竞态，记录非原子替换风险 |
| AT-10 | 受限。控制票据、防重放、路径和交换区隔离测试，合成 IPC 双会话同名上传 | 真实 RDPDR 双会话同名文件、只读拒写、交接与撤销后旧授权失效。受限新建另验双条件、二次确认、同名冲突、取消与原件保护、已成功创建文件断开后保留 |
| AT-11 | 受限。隔离 Axum 的 6 个恢复场景及 6 次停服重启复测通过，含强停后重启清理。另有无头能力单测 | 正式包及容器仍需验证断线、杀进程、重启和清理。用[容器冒烟](../scripts/rdp-container.py)逐架构验证归档与镜像无 GPU、无显示启动、Wasm MIME 和依赖 |
| AT-12 | 受限。Helper 解压启动、历史私有模块及降级分支检查。新增[无头开关与缺件恢复](../scripts/rdp-proxy-test/feature-flags.py)及[隐藏桌面原生开关](#at-12-隐藏桌面原生开关)均在本轮限定环境通过 | 六目标干净安装，分别关闭和恢复 RDP、原生、文件能力，检查其他协议和可见诊断 |

## SES-05 / AT-11 本机恢复实测

**后续独立复测**　[代理与同名路径记录](./rdp-web-proxy.md#同名路径和恢复复测)中，`ops-proxy-5b4d9a86/resume-recovery.log` 六场景、`resume-files.log` 文件及超时检查均通过。`ops-collision-dmgnfpyu/collision.log` 核对并发同名上传、跨会话隔离和任务实际路径，`placedPath` 失败数为 0。仅覆盖本机代理与合成 IPC。

**修复后**　Windows x64 本机[隔离 Axum 和 WSS 代理](./rdp-web-proxy.md#ses-05-与-at-11-恢复复测)搭配合成 IPC。`ops-proxy-e9608dbd/ses05-recovery-final.log` 记录断线恢复、主动断开、Helper 异常、正常停服、强停及过期均通过。5.130 秒收到完整帧，5.180 秒确认输入。过期场景在 29.803 秒仍保留进程和文件，30.223 秒拒绝新取票和未过期票据接入，30.224 秒确认回收。

正常停服在重启前已清理。强停当下文件仍在，重启后交换区、Helper 临时目录及两份独立租约清零，两个未登记的对照目录保持原样。`ses05-repeat.log` 另测正常停服、强停各 3 次，全部通过。`ses05-build-check.log` 复核 24 个共享输入。独立的 `target-backend/ses05-{desktop,server}-final.log` 分别为 55、51 项筛选测试通过。详见[代理复现步骤](./rdp-web-proxy.md#离线复现)。

**历史失败，仅适用于修复前的 `ops-proxy-75767bc6/recovery4.log`。** 断线后 5.086 秒收到完整帧，5.098 秒确认输入，原进程、文件和任务保留。另一会话在 29.802 秒仍保留，30.215 秒拒绝恢复，30.216 秒确认回收。主动断开、Helper 异常退出、正常停服重启均未留交换区或进程。强停宿主后重启清掉旧文件、交换区和租约，仍留一个 Helper 临时目录。[脚本](../scripts/rdp-proxy-test/recovery.py)据此返回非零。未验证真实远端、浏览器自动重连、生产服务和容器。

## OPS-01 反向代理实测

**受限。** [Windows x64 本机 HTTPS 代理记录](./rdp-web-proxy.md)覆盖真实 Axum 路由、权限、WSS、Wasm MIME、上传和下载。8,388,731 字节流式往返摘要一致，空文件、中文多级目录 ZIP、限额拒绝、传输中取消和停传超时均通过子项检查。慢传中刷新至脚本回 ACK 初测 39.19 ms，`ops-proxy-e9608dbd/ses05-files-final.log` 复测 42.85 ms。该组使用测试代理与合成 IPC，下载侧由夹具复制文件。浏览器大文件与真实 RDPDR 见 AT-07 的独立快照，仍需在正式代理、独立 Web 归档和两种容器架构下联验。

## §9.1 性能与首版判定

**已有无头分段数据，尚无端到端帧率或达标结论。** [Windows x64 连接进程基线](./rdp-bench.md)使用专用 SDK 与 1920 × 1080 合成桌面。20 次完整首屏确认 P95 345.55 ms，100 次按键至像素校验完成 P95 20.65 ms。仅滚动左上角 128 × 128 局部图案，60 秒内生成 1,800 个位置，接收端观察到 1,798 个完整位置。最终像素一致，静止 30 秒无重复帧。未经过 GPU 或 UI，不能把位置数或 ACK 当作实际呈现帧率。

以下端到端项目仍需按 1920 × 1080、单会话、已登录远端、LAN RTT ≤ 10 ms、排除人工确认，分平台记录 CPU、GPU、内存、带宽、实际呈现帧率及共享复制和上传耗时。

| 待测项 | 规格目标 |
| --- | --- |
| 首屏与回显 | 首屏 20 次 P95 ≤ 5 秒。输入至少 100 次，桌面 P95 ≤ 100 ms、Web ≤ 150 ms |
| 画面 | 滚动 60 秒平均 ≥ 25 帧/秒，静止 30 秒不重复整屏。另测 4K、双会话、兼容模式 |
| 弱网并发 | 增加 80 ms 延迟、限速 5 Mbps，边滚动边传文件，检查队列、取消和最终一致性 |
| 稳定性 | 连续 2 小时、移窗 50 次、开关 100 次，核对登录、资源、句柄与跨会话隔离 |

Wayland 原生嵌入、桌面文件剪贴板、正式 Web 包的大文件性能和 Alpine 双架构均缺少首版达标证据。
