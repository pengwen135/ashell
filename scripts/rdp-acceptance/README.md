# RDP 集中验收准备

## Windows x64 集中验收源码冻结

**实施期仅编写和静态自查，下面的命令全部待验。** [freeze.py](./freeze.py) 为一次集中验收建立共同输入。它不运行 Git、npm、Cargo、Go、构建或宿主，不安装依赖。已有浏览器快照、代理 fixture 和 Tauri 探针各有自己的改写、隔离与验证规则，继续使用原入口。

## 创建和验证

在本机 Windows x64、Python 3.13+、本地 D 盘的受控工作区执行。先完成整合并暂停写入源码、已安装依赖及离线输入。使用独占进程，禁止并发替换目录。不要在原证据目录内操作。

```powershell
python -I -B scripts/rdp-acceptance/freeze.py create
if ($LASTEXITCODE) { throw 'Freeze failed' }
```

每次在 D 盘根下独占创建随机短目录 `af-<12位小写十六进制>`，使用 Python 3.13 的 Windows 私有目录权限。仅以退出码 0 和最终输出的 `baseline.json SHA-256` 为准。把路径和摘要单独写入本批受信验收记录。目录碰撞或输入变化会失败，不覆盖、续写或删除旧目录。中途失败的目录不能作为基线。

```powershell
$base = 'D:/af-<本批编号>'
$sha = '<另存的64位小写摘要>'
python -I -B scripts/rdp-acceptance/freeze.py verify $base $sha --current --resources
if ($LASTEXITCODE) { throw 'Input drift' }
python -I -B scripts/rdp-acceptance/freeze.py verify $base $sha
if ($LASTEXITCODE) { throw 'Invalid frozen copy' }
```

使用独立可信的校验脚本。不能把待验目录现场算出的摘要当作信任依据。默认仅核对冻结目录，先核对外部摘要及三份子清单，再按实际文件集合和字节检查两份副本。`--current` 加查脚本所在仓库的当前白名单源码及已安装依赖，`--resources` 加查固定外部资源。可以分别使用。冻结后开发继续时，当前树发生变化不代表原副本损坏，不要向副本同步改动。比较基于内容与路径，未检测到变动不保证多文件系统原子快照。

## 输入边界

各清单为 UTF-8 JSON，键为按 Unicode 顺序排列的 NFC 相对路径，使用 `/` 分隔，值为文件内容的 SHA-256。拒绝非规范名称、路径穿越、大小写冲突、符号链接、目录联接及其他重解析点。只读外部资源清单允许普通和回环 UCRT64 下固定的四个 `gcc.exe`、`pkg-config.exe` 路径为硬链接，读取前后核对文件身份。其他输入拒绝硬链接。清单只保存相对路径和摘要。

| 清单 | 范围 |
| --- | --- |
| `source.json` | 相对 `source/`。根配置、前端锁、项目级 Cargo 配置、Tauri 配置和 x64 终端运行输入、三个 Cargo 清单和锁、Go 模块与可选 go.sum、Vue / TS、Rust、Go / C、WGSL、图标、验收驱动及用例。显式目录按扩展名枚举，包含未跟踪文件，不依赖 Git 索引。新增根文件、目录和扩展名要先审查并补入白名单 |
| `node_modules.json` | 相对独立的 `node_modules/`。复制本机已安装包、Windows 实体启动脚本及安装锁，核对顶层包属于项目锁。保留包内运行所需的 dist。排除 Vite 临时目录、缓存、隐藏配置和常见敏感文件。包内容摘要不能替代包来源审查，须使用受控、无个人文件的现有 npm 安装树 |
| `resources.json` | 相对 `D:/tools/`，只记摘要。包括专用 loopback SDK 头文件与链接输入、CMake 配置及运行 DLL、代理私有模块、winpty-rs 的 ConPTY 输入、选定 Rust、Go、GCC、OpenSSL 和 wasm-bindgen 工具。要求现有离线布局和唯一 crates.io 索引目录。不会复制 SDK、缓存或旧构建目录 |

首次创建时，`REQUIRED` 从现有递归和脚本枚举结果核对三平台宿主、渲染、文件模块、Helper、前端适配、用例和交接脚本，缺项列出具体路径。固定输入由 `FILES` 在读取时检查。技能资源仅收项目内 `skills/ashell-cli/SKILL.md`，不遍历技能目录。需要 tauri-build 时在工作副本内原样复制到 `src-tauri/resources/agent/skills/ashell-cli/SKILL.md`，核对源摘要，不取已有暂存件。新要求不追补旧封存清单。

本批必需输入含 `docs/rdp-experience.md`、Rust 的 `src-tauri/src/service/rdp/commands.rs` 和 Go 的 `paste.go`、`paste_test.go`。后两项位于 `crates/ashell-rdp/`，缺项自测逐一检查三个后端文件。

不复制 .git、用户配置、数据库、日志、target、仓库 dist、资源暂存 bin、生成的 public/rdp-wasm 或历史证据。源码目录必须只放可供验收的项目输入。脚本不读取个人配置来寻找工具，不做文件内容脱敏。未覆盖完整工具链、浏览器、Cargo 索引与所有 crate 包、安装包、签名、工作流及其他平台。Cargo.lock 与宿主的离线依赖清单仍须核对。资源摘要只能证明输入是否变化，非 SSPI、哈希钉选与运行隔离检查仍由现有驱动执行。

## 同基线分发

1. 验证基线后封存，所有输出放在基线外。按宿主另建全新的私有短目录，把 `source/` 的内容复制到各宿主工作根，需要前端的再把同批 `node_modules/` 复制到该根下的同名目录。禁止硬链接、目录联接和覆盖。分发前后按两份清单核对文件集合和内容，记录共同的基线摘要。不要直接在基线内调用构建脚本。
2. 每组单独设置临时目录、合成身份、Cargo 离线缓存及 target、Go 缓存和 npm 缓存。只读使用获准的本机输入。仅在子进程启用 Cargo offline、npm offline 并关闭更新提示，Go 使用本机工具链、禁代理和校验服务。若加载 rdp-env.ps1，须先将其共享输出及缓存设置重定向到专属路径，再调用驱动。
3. **前端与 Wasm** 使用独立副本的 [build-rdp-web.mjs](../build-rdp-web.mjs)。本批生成的 JS/Wasm 另存摘要，再交给 [Web](../test-rdp-web.mjs)、[浏览器](../test-rdp-ui.mjs)和支持 `RDP_UI_WASM` 的宿主。集中验收必须显式传入本批产物和摘要，见下文。
4. **Tauri、代理、回环** 使用各自的副本和输出。按[严格探针](../test-rdp-tauri/README.md)复用同版宿主，按[代理记录](../../docs/rdp-web-proxy.md)新建未注入 fixture，不传 `-Previous`。代理验收传该 fixture 自己的外部摘要，注入版另建。按[回环记录](../../docs/rdp-loopback.md)使用专用非 SSPI SDK 和 127.0.0.1 合成 peer。会写入固定共享位置的历史脚本不能直接照抄执行。Rust、Go 和渲染组件分别使用独立输出。以[集中清单](../../docs/rdp-acceptance.md#集中待验清单)划分子项，不混报平台、二进制和历史证据。

## Windows x64 回归入口（待验）

在完成同批校验的独占工作副本根目录，用 PowerShell 7、Node 24+ 和 Python 3.13+ 执行。先准备离线工具和专用非 SSPI `RDP_UI_SDK`。按下文设置 `RDP_UI_WASM`、`RDP_UI_WASM_JS_SHA256`、`RDP_UI_WASM_BG_SHA256`。`-OutputParent` 使用仓库、基线、历史证据和工具目录之外已经存在的实体目录，建议使用无空格短路径。若加载 `rdp-env.ps1`，将 `CARGO_HOME` 指向含离线注册表和 winpty 输入的私有副本，并按前文重定向共享缓存。Tauri 要求输出位于 `CARGO_HOME` 的父目录之外，例如分别使用 `D:/<私有输入根>/cargo` 和 `D:/<本批输出根>`。

```powershell
./scripts/rdp-acceptance/windows-regression.ps1 -OutputParent 'D:/<本批输出根>' `
  -Baseline $base -BaselineSha256 $sha -Suite All
```

- `-Suite Browser` 分跑 Chrome 中文和 Edge 英文。包含 Web 渲染、1328×784 主界面、保存密码直连、输入、光标、新旧快捷键能力、Axum 和真实回环。`-NegativeLoopback` 加入通道静默及拒绝，`-Files` 加入放置与交接。带 `RDP_UI_PEER_BIN` 时，需重编的通道负例及文件回环标为未测。
- `-Suite Desktop` 运行严格 DX12 的关闭与恢复配对，以及同批宿主的独立窗归还。`-Suite Bench` 运行 20 个 1080p 合成样本，最后一轮加入输入回显、连续滚动和空闲观察。`-Suite All` 涵盖三组。各组都执行契约与冻结自测。前端单测和类型构建、Rust desktop/server、Go/cgo 和独立 C 用例按集中清单另跑。
- 输出在新建的 `rdp-regression-*`。`results.json` 保存逐项退出码、日志位置和未测原因。浏览器各自的 `ashell-rdp-ui-*` 保存 PNG、`experience.json` 和 `split-timing.json`。`rdp-tauri-cycle/session-*.json` 保存数字链路。`ops-bench-*/trial/` 保存 `sources.json`、`samples.jsonl` 和 `summary.json`。前置校验失败时不启动回归，缺失浏览器或被跳过的选中场景保留未测记录。选中项失败或未测时，入口退出非零。
- 快捷键在隔离页面模拟可信手势、剪贴板格式和 Helper 格式回执，覆盖无能力、仅 textPasteV1、双能力、远端内部复制粘贴、显式结束远端模式、本机粘贴入口及取消。真实回环保留颜色、ACK、输入、双向文本和文件，独立 pasteLoop 用合成 peer 验证 CLIPRDR 公告回执、Ready/Commit、远端按键、UTF-16 内容、失败及迟到回执。该场景单独构建 peer 和 Helper，不复用显示 peer。120 次拖动保留原统计并记录事件等待、处理至派发及 CDP 往返，属于合成测量。实际远端 RTT、系统剪贴板和 mstsc 对照仍需独立验收。

复用前核对本批源清单、构建输入及独立留存的摘要。`RDP_UI_PEER_BIN` 指向只读显示回环 `bin`，`RDP_UI_PEER_PINS` 指向包含 Helper、peer、运行 DLL 和运行清单的 JSON。`RDP_UI_ROUTER` 指向 `ui-router.exe`，`RDP_UI_ROUTER_PINS` 需要 JSON 中恰有 `ui-router.exe`、`conpty.dll`、`winpty.dll` 三条摘要。`D:/qa-rdp-4b675f85` 的 `real-peer-pins.json`、`real-router-pin.csv`、`reuse-artifacts.json` 仅作上一轮出处参考，其中 router CSV 只有 EXE 摘要。源码变动涉及 Helper、Router 和 Tauri 时，使用本批构建，旧缓存的复用仍按各驱动的离线构建边界执行。

## Helper 独立 C 用例（集中待验）

全部实施整合后按目标在同一批次集中执行一次。`go test` 不自动编译或运行 `testdata/` 下的五个 C 入口。使用已核对的完整冻结副本，在 `crates/ashell-rdp/` 下编译，保留相对包含路径。下文 Unix peer 和浏览器驱动的精简副本只取顶层 Helper 文件，不能用作这五项的源码。与同目标 cgo Helper 共用同批专用 FreeRDP 3.35.0 / WinPR SDK、编译器和已核对的私有运行库。Windows 使用非 SSPI 回环 SDK，Unix 按本机架构另核 SDK。每行生成一个独立可执行文件，输出放在本批新建私有目录。

| 入口与传给编译器的全部源文件 | 已由预处理器包含或用例提供 |
| --- | --- |
| `testdata/cursor_test.c cursor.c` | 光标实现另编一次，与入口一起链接 |
| `testdata/drive_status_test.c` | 内含 `drive_status.c`，替代通道查询 |
| `testdata/drive_ready_test.c` | 内含 `drive_status.c`，经它引入 `drive_ready.h` |
| `testdata/file_clipboard_test.c` | 内含 `file_clipboard.c`，用例提供 `ash_clear_text` |
| `testdata/mapping_test.c` | 内含 `drive_status.c` 和 `mapping.c` |

1. 将 `PKG_CONFIG_LIBDIR` 限定为该 SDK 的 `lib/pkgconfig`，清空外部 `PKG_CONFIG_PATH`。对 `freerdp-client3 freerdp3 winpr3` 分别取 `pkg-config --modversion`、`--cflags`、`--libs`，逐次检查退出码、三个版本及路径。仅用本批 SDK，禁止回落系统同名库。
2. 每行按 `cc <cflags> <平台宏> -UNDEBUG <该行源文件> -o <独立输出> <libs>` 传参，展开为独立参数，库放在源文件后。Windows UCRT64 用 `gcc` 并加 `-D__STDC_NO_THREADS__=1`，Linux / macOS 使用本机编译器，不加该 Windows 宏。所有单元都须开启断言，移除 `-DNDEBUG`，不能用 `-DNDEBUG=0`。不得再传已包含的生产文件、通配符、cgo 对象或其他入口。
3. 每次成功链接后运行该行新产物，核对私有动态库解析，逐项记录命令、基线与 SDK 摘要、产物摘要、日志和退出码。启动失败、非零退出、断言中止或超时立即停止，余项记未执行。PowerShell 设置 `$ErrorActionPreference = 'Stop'`，每次原生命令后立即检查 `$LASTEXITCODE`，POSIX shell 逐条检查状态，禁止用管道末项或最后一次成功覆盖前序失败。五项均编译且运行成功才能记录整组通过。只验证合成回调，不证明真实桌面、登录或文件互操作。

## 同批 JS 和 Wasm（待验）

在上述离线环境中，从同一基线分出的全新 Wasm 工作根执行一次。预先设置私有 `CARGO_TARGET_DIR`、`CARGO_HOME`、`CARGO_NET_OFFLINE=true` 和匹配的 `WASM_BINDGEN`。输出目录须原先不存在。将下列路径和两条 SHA-256 连同基线摘要、工具版本、构建日志独立留存，封存产物，禁止并发修改。

```powershell
if (Test-Path -LiteralPath public/rdp-wasm) { throw 'Expected fresh output' }
node scripts/build-rdp-web.mjs
if ($LASTEXITCODE) { throw 'Wasm build failed' }
$pair = (Resolve-Path -LiteralPath public/rdp-wasm).Path
$pair
Get-FileHash -Algorithm SHA256 -LiteralPath "$pair/rdp_web.js","$pair/rdp_web_bg.wasm"
```

为每个宿主使用独立、一次性的 PowerShell 子进程，在对应的私有源码副本根下设置以下三项。用外部记录替换占位符，不能从待验副本重新计算信任值。仅支持 Windows Python 3.13+ 和本地硬盘卷的绝对路径，不用映射盘、SUBST、UNC、重解析点或硬链接。不要设置用户或系统变量。

```powershell
$env:RDP_UI_WASM = '<本批产物绝对目录>'
$env:RDP_UI_WASM_JS_SHA256 = '<rdp_web.js 的 SHA-256>'
$env:RDP_UI_WASM_BG_SHA256 = '<rdp_web_bg.wasm 的 SHA-256>'
python -I -B scripts/rdp-acceptance/wasm.py
if ($LASTEXITCODE) { throw 'Wasm pins rejected' }
```

下面每条命令单独按上面的步骤准备环境并检查退出码，失败即停，保留日志。代理用已核对本批 fixture 摘要的构建名替换占位符，沿用已有 Python 环境。resize 和 cursor 仍各自生成私有快照。Tauri 设全新 `RDP_TAURI_TMP`，浏览器设私有 `RDP_UI_TMP`，均使用专用回环 SDK、合成身份。浏览器的 `--input` 单独运行，不与回环模式混用。

```powershell
python -I -B scripts/rdp-proxy-test/run.py 'ops-proxy-<本批8位十六进制>'
python -I -B scripts/rdp-loopback/resize-ui.py
python -I -B scripts/rdp-loopback/cursor-ui.py --handover
node scripts/test-rdp-tauri.mjs --fresh --overlap --require-cursor
node scripts/test-rdp-ui.mjs "$env:RDP_UI_WASM" --loopback --strict-loopback
node scripts/test-rdp-ui.mjs "$env:RDP_UI_WASM" --loopback --files --file-handover
node scripts/test-rdp-ui.mjs "$env:RDP_UI_WASM" --input
```

[文件交接](../test-rdp-ui-loopback/file-handover.mjs)复用同批 JS/Wasm 和回环 SDK，独立准备工作目录，由驱动构建本轮 Helper 和 peer。仅可追加 `--en`，不得与 `--strict-loopback` 或 `--input` 合并。保留传输中移窗、收回及最终文件核对记录。

[代理](../rdp-proxy-test/run.py)与[回环快照](../rdp-loopback/resize-ui.py)通过 [wasm.py](./wasm.py) 在复制前和复制后分别核对两文件，记录输入模式和摘要。[光标入口](../rdp-loopback/cursor-ui.py)通过 runpy 复用同一快照。保留完整的 scripts 目录布局，代理模块加载时即定位辅助文件，后续中断用例重定向代理脚本目录不影响它。三项中只要出现任何一项，就要求全部有效，不能指向历史 `ops/latest`，不读取随附清单。三项全部缺省时只有驱动允许沿用历史目录，仍要求原 `SHA256SUMS` 两条记录匹配。两种方式都只复制指定的两个文件。

Tauri 和公共浏览器驱动没有新增摘要参数。浏览器直接读取位置参数目录，结束后再次执行上面的 `wasm.py` 检查，保留前后记录。Tauri 仅在打包时读取目录，`--run` 复用旧包，不能用它切换输入。每次打包后在该子进程核对实际 dist，任一不符不得计入同版结果。

```powershell
$env:RDP_UI_WASM = Join-Path $env:RDP_TAURI_TMP 'dist/rdp-wasm'
python -I -B scripts/rdp-acceptance/wasm.py
if ($LASTEXITCODE) { throw 'Tauri bundle differs' }
```

新冻结清单不再包含历史 Wasm 三文件。旧基线仍可按其外部摘要仅验证封存内容。用新脚本对旧基线做 `--resources` 或 `--current` 会报告清单差异，历史复核须配套当时的可信脚本和输入。不要重写旧清单或把旧摘要沿用到本批。

resize 和 cursor 都用 `--loopback --strict-loopback`，Chrome 与 Edge 共用各自快照内已核对的 `wasm/`，Edge 追加 `--en`。分别记录浏览器日志、隔离与资源回收，缺失浏览器标为未测。resize 缺 Chrome 会失败，Edge 可跳过。cursor 缺 Edge 时不产生该轮日志，不能凭总退出码记作双浏览器通过。

## 合成测试（待验）

`python -I -B scripts/rdp-acceptance/test_wasm.py` 的[合成用例](./test_wasm.py)覆盖无附带清单、无关文件、参数缺失、错误摘要、复制损坏、历史兼容、禁止回退、路径与链接拒绝。无需启动宿主。

集中阶段执行 `python -I -B scripts/rdp-acceptance/test_freeze.py`。[用例](./test_freeze.py)只在新建的合成临时目录造小文件，覆盖首次冻结关键文件缺失、项目技能单文件边界、未跟踪源码、排除规则、稳定排序、独立摘要、变动与篡改、链接和拒绝覆盖。只有用例自己的临时目录随用例清理。无创建符号链接权限时该项跳过，另有重解析点模拟检查，不申请提升权限。

## GFX-01 Unix 共享帧验收

**Linux、macOS 的 x86_64、ARM64 四种组合均待实机验证。** 仅验证 [Rust 父进程](../../src-tauri/src/service/rdp/tests/unix.rs) 与 [Go/cgo 测试进程](../../crates/ashell-rdp/shared_unix_test.go) 的本地共享帧通道，无需账号、远端或窗口。Linux GTK/X11/Vulkan 与 macOS NSView/Metal 宿主已编码，以下无窗口用例不覆盖呈现。

图形验收另用同版真实桌面包，按[平台依赖](../../docs/rdp-build.md#ops-01-linux-桌面依赖)检查安装包。仅在私有进程用 `ASHELL_RDP_UNIX_SHARED=1` 尝试原生，`ASHELL_RDP_NATIVE=0` 优先禁用。Linux 需本地 X11、SHAPE ≥ 1.1 和可用 Vulkan，Wayland 回画布。当前 Windows 缓存缺 GTK/GDK X11 和 Apple AppKit/QuartzCore 等绑定，缺件记受阻，不能把共享帧通过当作图形实测。

### 干净副本的 desktop 前置条件

[build.rs](../../src-tauri/build.rs) 始终扫描内置图标，启用 [desktop](../../src-tauri/Cargo.toml) 时还调用 tauri-build。Linux 和 macOS 都使用 [基础配置](../../src-tauri/tauri.conf.json) 的 `bundle.externalBin` 和 `bundle.resources`，不套用 Windows 配置。直接运行 Cargo 不会代跑前端、sidecar 构建及资源同步命令。按 [CI 的 Rust 检查步骤](../../.github/workflows/ci.yml) 创建空的、无执行权限的 `src-tauri/binaries/app-ai-<host triple>`，并把同批 [SKILL.md](../../skills/ashell-cli/SKILL.md) 原样复制到指定资源路径。只供文件存在性校验，不设置 `TAURI_CONFIG`，不调用占位文件、Tauri CLI、应用或发布任务。**整份副本及 target 禁止发布，不能证明真实 sidecar、安装包、签名或部署有效。**

使用已备妥的本机 Python 3.11+、Go 1.25+、默认 C 编译器、pkg-config 和专用 FreeRDP 3.35.0 SDK。按 [rdp-build.py](../rdp-build.py) 的 Unix 安装布局准备 `include`、`lib/pkgconfig`、同架构动态库及链接名，包括 FreeRDP、WinPR、OpenSSL、zlib。SDK 前缀用无空格的本地绝对路径。Linux 需要 patchelf 和 ldd，macOS 需要 otool、install_name_tool 和 codesign。限原生单架构，禁止交叉编译、下载、修改 SDK 或复用旧输出。提前核对 SDK 来源、源码基线与工具版本，停止并发写入。

另需本机 Rust stable、Cargo、对应宿主标准库、C/C++ 编译器和链接器、make、CMake 以及锁文件所需的全部离线 crate 和原生依赖。按[平台矩阵](../../.github/workflows/build.yml)只用原生 Linux glibc 或 macOS，Rust、Go、SDK 和机器架构一致。不要用 Rosetta、交叉目标、musl、通用二进制或其他平台的缓存代验。

- Linux 参照 Ubuntu CI，预备 `libwebkit2gtk-4.1-dev`、`libayatana-appindicator3-dev`、`librsvg2-dev`、`libx11-dev`、`libxext-dev`、`patchelf`、`xdg-utils`、`pkg-config` 和 Ninja。确认 GTK 3、GLib、JavaScriptCoreGTK 4.1、libsoup 3、D-Bus、字体库和 OpenSSL 开发文件可用。Rust desktop 的 native-tls 等系统依赖与 peer 的私有 SDK 分开。
- macOS 预备已配置的 Xcode Command Line Tools、Clang、匹配的 macOS SDK 与 AppKit、Foundation、WebKit、Security 等系统框架。peer 的临时签名无需开发者凭据。

### 集中执行命令（待验）

从同一批已核对摘要的只读 Unix 源码快照根目录启动独占离线 POSIX shell。快照需保留下列源码、锁、图标和入库技能文件，不用 Windows 冻结工具。仅使用可信的绝对 PATH 项和已就绪的本机工具链，不使用个人配置或自动安装工具的代理。预设三个绝对物理路径，macOS 临时目录使用 `/private/tmp` 等实际路径。

- `SDK` 指向专用 SDK 前缀，允许其内部由 peer 脚本校验的动态库别名。
- `CARGO_HOME` 指向独占的离线缓存，含本批锁定的索引、包和所需源码，不含凭据、目标重定向或自定义 runner。
- `BATCH` 指向仓库、快照、SDK 和缓存之外尚不存在的新目录，其父目录必须已存在且受控。禁止链接、共享写入或并发替换路径。下列命令只在新目录内生成测试副本和输出，失败保留现场，换新目录重试。缺工具或资源即记录受阻，不联网补齐。

```sh
set -eu
set -C
umask 077
: "${SDK:?}" "${BATCH:?}" "${CARGO_HOME:?}"
export SDK BATCH CARGO_HOME CARGO_NET_OFFLINE=true
unset LD_LIBRARY_PATH DYLD_LIBRARY_PATH LD_PRELOAD DYLD_INSERT_LIBRARIES
unset TAURI_CONFIG CARGO_BUILD_TARGET RUSTC RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER CDPATH
unset PKG_CONFIG_PATH PKG_CONFIG_LIBDIR OPENSSL_DIR OPENSSL_LIB_DIR OPENSSL_INCLUDE_DIR
triple=$(rustc -vV | sed -n 's/^host: //p')
case "$(uname -s)/$(uname -m)/$triple" in
  Linux/x86_64/x86_64-unknown-linux-gnu|Linux/aarch64/aarch64-unknown-linux-gnu) ;;
  Darwin/x86_64/x86_64-apple-darwin|Darwin/arm64/aarch64-apple-darwin) ;;
  *) echo "Unsupported or mismatched Rust host: $triple" >&2; exit 1 ;;
esac
python3 -I -B - "$triple" <<'PY'
import os, stat, sys
from pathlib import Path

src = Path.cwd()
batch, sdk, cache = (Path(os.environ[k]) for k in ("BATCH", "SDK", "CARGO_HOME"))
def directory(p):
    if not p.is_absolute() or ".." in p.parts:
        raise SystemExit(f"Expected absolute physical path: {p}")
    for part in [*reversed(p.parents), p]:
        if not stat.S_ISDIR(part.lstat().st_mode):
            raise SystemExit(f"Linked or invalid directory: {part}")

directory(batch.parent)
for base in (src, sdk, cache):
    directory(base)
    if batch.is_relative_to(base) or base.is_relative_to(batch):
        raise SystemExit("Overlapping batch path")
batch.mkdir(mode=0o700)
dst = batch/"source"
dst.mkdir()

def copy(p, target):
    mode = p.lstat()
    if stat.S_ISDIR(mode.st_mode):
        target.mkdir()
        for child in p.iterdir():
            copy(child, target/child.name)
    elif stat.S_ISREG(mode.st_mode) and mode.st_nlink == 1:
        with open(p, "rb", opener=lambda n, f: os.open(n, f | os.O_NOFOLLOW)) as reader:
            data = reader.read()
        with target.open("xb") as writer:
            writer.write(data)
    else:
        raise SystemExit(f"Linked or special input: {p}")

for name in """
.cargo/config.toml scripts/rdp-build.py scripts/rdp-stage.py scripts/rdp-acceptance/unix-peer.py
crates/rdp-renderer/Cargo.toml crates/rdp-renderer/src skills/ashell-cli/SKILL.md
src-tauri/Cargo.toml src-tauri/Cargo.lock src-tauri/build.rs src-tauri/tauri.conf.json
src-tauri/src src-tauri/assets/icons-default src-tauri/icons src-tauri/capabilities
""".split():
    directory((src/name).parent)
    (dst/name).parent.mkdir(parents=True, exist_ok=True)
    copy(src/name, dst/name)
go = src/"crates/ashell-rdp"
directory(go)
(dst/"crates/ashell-rdp").mkdir()
for p in go.iterdir():
    if p.name in ("go.mod", "go.sum") or p.suffix in (".go", ".c", ".h"):
        copy(p, dst/"crates/ashell-rdp"/p.name)

tauri = dst/"src-tauri"
(tauri/"binaries").mkdir()
stub = tauri/"binaries"/("app-ai-"+sys.argv[1])
with stub.open("xb"):
    pass
skill = dst/"skills/ashell-cli/SKILL.md"
resource = tauri/"resources/agent/skills/ashell-cli/SKILL.md"
resource.parent.mkdir(parents=True)
copy(skill, resource)
if stub.stat().st_mode & 0o111 or not skill.stat().st_size or skill.read_bytes() != resource.read_bytes():
    raise SystemExit("Invalid test-only resources")
PY
mkdir "$BATCH/home" "$BATCH/tmp"
export HOME="$BATCH/home" TMPDIR="$BATCH/tmp"
cd "$BATCH/source"
WORK="$BATCH/peer"
python3 -I -B scripts/rdp-acceptance/unix-peer.py --sdk "$SDK" --work "$WORK" \
  >"$BATCH/peer.log" 2>&1 || { cat "$BATCH/peer.log"; exit 1; }
cat "$BATCH/peer.log"
WORK=$(cd "$WORK" && pwd -P)
case "$(uname -s)" in
  Linux)  ASHELL_RDP_TEST_PEER="$WORK/bin/rdp-peer.test" ;;
  Darwin) ASHELL_RDP_TEST_PEER="$WORK/MacOS/rdp-peer.test" ;;
  *) exit 1 ;;
esac
test -x "$ASHELL_RDP_TEST_PEER"
export ASHELL_RDP_TEST_PEER
mkdir "$WORK/rust-tmp"
export TMPDIR="$WORK/rust-tmp" CARGO_TARGET_DIR="$WORK/target"
case_name=service::rdp::tests::unix::rdp_unix_shared_cross_process
cd src-tauri
log="$WORK/rust-peer.log"
cargo test --locked --offline -j 2 --target "$triple" --lib --features desktop -- \
  --ignored --exact "$case_name" --test-threads=1 --format pretty >"$log" 2>&1 ||
  { cat "$log"; exit 1; }
cat "$log"
grep -Fx 'running 1 test' "$log"
grep -Fx "test $case_name ... ok" "$log"
grep -F 'test result: ok. 1 passed; 0 failed; 0 ignored;' "$log"
```

[unix-peer.py](./unix-peer.py) 只在新建的 0700 目录内保存 Go 源码副本、缓存和产物。它检查源码变化、pkg-config 版本与路径、库架构和来源，调用既有 `unix_runtime` 打包运行库。Linux 将 peer 的搜索路径收窄至 `$ORIGIN/rdp-lib`，库使用 `$ORIGIN`。macOS 将临时签名后的库移至与 `MacOS` 同级的 `Frameworks`，对应 `@loader_path/../Frameworks`，再核对签名。只对验收副本做 ad hoc 签名。两端都用 [rdp-stage.py](../rdp-stage.py) 的 `machine` 和 `unix_closure` 检查最终布局。

入口以空环境执行 `-test.list=^TestUnixSharedPipePeer$`，只确认能加载并列出唯一目标。保留输出的绝对路径、`peer.json` 及其外部 SHA-256，与本批基线一起记录。清单覆盖 Go 构建源、选定 SDK 输入、运行库原件和最终产物，不代替完整 SDK 可信来源核对。Rust 保留 `env_clear`，通过真实管道和描述符启动测试。须同时满足命令成功和三项日志检查，零用例、跳过或缺少平台均不得记为通过。失败保留现场，复试另建目录。

集中阶段另在含测试文件的同版源码根目录运行 `python3 -I -B scripts/rdp-acceptance/test_unix_peer.py`。[合成用例](./test_unix_peer.py)仅使用临时文件和模拟工具输出，覆盖目录冲突、源码与链接边界、错误版本和架构、两种布局、库摘要不符及空环境下的用例计数，不能替代实机验收。
