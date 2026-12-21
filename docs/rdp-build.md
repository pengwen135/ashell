# RDP 构建与交付

## Fork Windows x64 便携包实施设计与发布契约

仅在 `pengwen135/ashell` 的 `main` 手动运行 [Windows 便携工作流](../.github/workflows/windows-portable.yml)。只读检出当前提交，干净构建 Wasm、FreeRDP Helper 和 Tauri MSVC release。启用 custom-protocol，使用 `--no-bundle`，显式执行打包前检查。无需签名密钥，不生成安装器、CLI 二进制或更新清单。原 `v*` 多平台发布流程独立保留。

1. 同一工作目录构建并核对程序、AI、终端、技能、说明书、嵌入资源和 RDP 清单。按 PE 导入决定是否从 Cargo.lock 锁定的 crate 提取 WebView2Loader。校验私有暂存与 OpenSSL 模块约定，禁止复用旧程序或验证包。
2. 解压逐项比对 SHA-256，复查架构、依赖和 Helper。仅向 127.0.0.1 临时端口发起合成连接，接收即断开，不进入认证。检查失败不上传。成功仅上传一份 ZIP，在摘要记录提交、文件名及 SHA-256。
3. 发布人下载并核对摘要后，用 `gh release create <独立非v标签> <原ZIP> --repo pengwen135/ashell --target <完整提交SHA> --latest=false` 发布同一文件。标签须全新且不与分支同名。工作流不写标签或 Release，不触发 Docker。CLI 对应版本资产缺失时提示 `CLI_RELEASE_UNAVAILABLE`。更新仅使用 fork 的签名清单，便携发布不替代签名更新。

首次托管运行在 Wasm 离线解析时缺少 ash，未出包。完整预取修正后仍待统一复验、ZIP 下载复核及干净 Windows 实机启动。回环检查不覆盖真实登录或可见桌面。

## OPS-01 交付约定

桌面文件的同版配套、权限开关和回退见[桌面文件交付与实施对照](./rdp-desktop-files.md)。

本地默认 Tauri 构建保留现有配置，不强制准备 RDP。正式桌面构建在干净检出中先构建 Wasm，再编译 Helper，生成专用 Tauri 覆盖配置。启用 RDP 的任务中任一步出错即停止。CLI 沿用独立打包，AI sidecar 仍使用 app-ai。只运行验证命令不会上传产物。

| 目标 | 交付方式和验证边界 |
| --- | --- |
| Windows x64 | NSIS 使用 externalBin 和根目录 DLL 映射。便携包单独复制并复查。已在 GNU 开发构建实测暂存与解压后启动，未验收 MSVC 安装包 |
| Windows ARM64 | 原生 cgo Helper、6 个根目录 ARM64 DLL 和同架构私有 provider。交叉编译和 PE 检查通过，原生测试、签名与 NSIS 安装待验证 |
| Linux x64、ARM64 | deb/rpm 在 /usr/bin 放 Helper，在 /usr/lib/ashell-rdp 放私有库。构建时核对 ELF、ldd 和无环境启动，尚未实机验收 |
| macOS Intel、Apple Silicon | Helper 在 Contents/MacOS，依赖在 Contents/Frameworks。使用 install_name_tool 重写引用，先签依赖再签 Helper。现有流程只做 ad hoc 签名，尚未通过 Developer ID、公证和干净机验收 |
| Alpine amd64、arm64 | 每个原生 runner 构建对应 musl Helper，输出独立 Web 归档和 Docker 内容。未在 Windows 本机运行容器 |

### GFX-01/03 桌面渲染依赖（待整合验收）

`src-tauri` 通过 `desktop` 启用可选的 `../crates/rdp-renderer`。隔离副本保留该相对路径、清单及含 WGSL 的源码。无头构建继续用 `--no-default-features --features server`。渲染 crate 固定 wgpu 24.0.5，关闭默认特性，保留 Windows DX12 和 WGSL。Linux 由 wgpu 的目标依赖启用 Vulkan 和 GLES，Linux 宿主显式选择 Vulkan。窗口句柄可用 `wgpu::rwh`。

macOS 已配置 `metal` 和 `wgsl`。在独占副本中，基于原锁分别对渲染 crate 和 src-tauri 运行 `cargo metadata --offline --format-version 1 --filter-platform x86_64-pc-windows-gnu`，再加 `--locked` 复核。两份锁各仅新增 `wgpu-hal 24.0.4 → block 0.1.6` 直接依赖，包版本、来源与校验和未变。该解析只核对 Windows GNU 目标，当前离线缓存缺少 `metal` 和 `block` 的归档，macOS 仍需备齐同版缓存后验证锁定构建。

宿主仅在 `desktop` 下按平台直接引用现有锁定包。Linux 使用 GTK 3（`gtk 0.19.0`，`v3_24`），从 Tauri 的 `gtk_window()` 取得宿主，用 `gtk::gdk`、`gtk::glib` 和 `gdkx11 0.19.0` 处理 X11。macOS 用 `objc2 0.6.5` 和 AppKit，在主线程核对 `ns_window()` 与 `PlatformWebview` 的归属，为 WKWebView 添加同级 `NSView`。直接依赖 `objc2-quartz-core 0.3.2` 关闭默认特性，仅请求 `std`、`CALayer`、`CAMetalLayer`、`objc2-core-foundation`，未引入 `objc2-metal`。保留原剪贴板特性。宿主锁在同样的离线 Windows GNU 解析中只增加上述四条直接依赖，尚待两端原生编译和实机验收。

Linux GTK/X11/Vulkan 与 macOS NSView/CAMetalLayer/Metal 宿主已编码，x64、ARM64 均未实机验证。仅私有桌面进程显式设 `ASHELL_RDP_UNIX_SHARED=1` 才尝试，`ASHELL_RDP_NATIVE=0` 优先禁用。Linux 要求 GTK 初始化前成功调用 `XInitThreads`，实际 GDK 后端为 X11，显示名为本地 `:N` 或 `:N.S`，两条连接核实同一本地 X 服务，SHAPE ≥ 1.1 且输入区域为空。Wayland 或原生条件不足时回画布。两端仍须验证实际呈现、裁剪、交接、资源回收、设备丢失和同会话降级。当前 Windows 离线缓存缺 Linux 的 `gtk`、`gdkx11` 及 Apple 的 `objc2`、`objc2-app-kit`、`objc2-quartz-core` 等绑定归档，须在对应宿主备齐锁定依赖。不能据此宣告原生支持。

### OPS-01 Linux 桌面依赖

两个 Ubuntu 桌面目标均需 `libx11-dev`、`libxext-dev` 提供头文件和链接名。[X11 宿主](../src-tauri/src/service/rdp/native/linux/x11.rs)直接链接 X11、Xext，即使关闭原生渲染也需要客户端动态库。deb 用 `libx11-6`、`libxext6`，rpm 在 x86_64 和 aarch64 均用 `libX11.so.6()(64bit)`、`libXext.so.6()(64bit)`。不新增显示服务、GPU 或 Vulkan 驱动安装要求。Web/Alpine、`server` 和独立 Helper 不引入这些桌面依赖。

[桌面覆盖](../scripts/rdp-stage.py)保留 `ca-certificates` 和私有库文件映射。Tauri 配置合并会替换数组，现有基础配置没有 Linux `depends`，不手抄打包器的 GTK、WebKit 等默认项。[布局用例](../scripts/rdp-ci-layout.py)只检查覆盖与基础配置。集中验收时逐架构用 `dpkg-deb -f "$DEB" Architecture Depends`、`rpm -qp --requires "$RPM"` 和 `rpm -qp --qf '%{ARCH}' "$RPM"` 核对实际依赖，确认默认项保留、无重复。另查桌面主程序及无头产物的 `readelf -d` 和干净机安装，确认直接链接仅在桌面端。

### FIL-03 桌面文件剪贴板

前端、Rust 桌面命令与 Go/C Helper 须同版。Windows 双向，macOS 仅本机 APFS 普通文件出向，Linux 仅本机 X11/XFixes 有条件双向，入向另需私有暂存。Wayland 与 XWayland 禁用文件剪贴板。上述路径仅已编码，x64 与 ARM64 均待实机验证。方向、单向提示、首次出向 ACK 和 INCR 限制见[平台交付边界](./rdp-desktop-files.md#平台方向与暂存边界)。

[宿主清单](../src-tauri/Cargo.toml)仅在 Linux 目标声明可选 `x11rb`，精确版本 `=0.13.2`、`default-features = false`、`features = ["xfixes"]`，由 `desktop` 启用。[锁文件](../src-tauri/Cargo.lock)沿用 `x11rb` 与 `x11rb-protocol` 0.13.2。该声明不增加系统包、GPU 或无头服务依赖。XFixes 是运行时 X 服务扩展要求，独立于渲染的 SHAPE、Vulkan 和 `ASHELL_RDP_UNIX_SHARED`。`ASHELL_RDP_NATIVE=0` 只关原生渲染，`ASHELL_RDP_FILES_ENABLED=0` 同时关闭交换区文件能力与文件剪贴板。

### 输入、输出和检查

- Go 1.25.1，CGO_ENABLED=1，FreeRDP 与 WinPR 3.35.0，Windows x64 使用 MSYS2 UCRT64 GCC 16.2.0，ARM64 使用 LLVM-MinGW 20261215。两个 Windows 目标使用 OpenSSL 4.1.1-3、zlib 1.4-3。其他平台使用 OpenSSL 3.5.6、zlib 1.3.2。源码、绑定 CLI 及 Windows 包均校验 SHA-256，见 scripts/rdp-build.py、scripts/rdp-ucrt64.sha256 和 scripts/rdp-clangarm64.sha256。归档若已下架，须从可信缓存提供原文件，禁止跳过校验。安装工具使用隔离目录，路径避免空格。
- Rust 1.100.1、wasm32-unknown-unknown、wgpu 24.0.5、wasm-bindgen 0.2.130。两个独立 crate 各自保留 Cargo.lock。先按 rdp-web 清单执行 `cargo fetch --locked`，不按目标过滤，以备齐离线解析所需的跨平台依赖。随后离线执行 `cargo build --locked --release --target wasm32-unknown-unknown`，并复查锁文件和 Wasm 摘要。未承诺整个安装包逐字节一致，宿主 SDK、系统工具和 Alpine 的 apk 仓库仍影响结果。
- 需要 Python 3.10+、Node 22、curl 和 tar。Unix 另需 C/C++ 编译器、Perl、make、CMake、Ninja、pkg-config，Linux 需要 patchelf。Windows 使用系统 tar 解包 zstd，Rust 桌面发布沿用 MSVC，Go 使用独立 MinGW 编译。
- RDP 暂存目录必须为空。rdp-manifest.json 记录目标、版本与每个文件摘要，rdp-licenses 收录 Go、FreeRDP/WinPR、OpenSSL 和 zlib 许可证。不要混用不同批次的 DLL。将暂存目录作为受信任构建输出，摘要文件本身不替代签名。

在干净的工作副本执行下列步骤。请使用新建的外部目录作为 WORK，先准备好仓库既有前端及 AI 依赖。在 Windows PowerShell 中把 "$WORK" 改为对应目录变量即可。

```bash
set -eu
python scripts/rdp-build.py wasm --work "$WORK/web"
python scripts/rdp-build.py helper --work "$WORK/sdk" --stage "$WORK/stage"
python scripts/rdp-stage.py check "$WORK/stage"
python scripts/rdp-stage.py desktop "$WORK/stage"
npm run build
python scripts/rdp-stage.py wasm dist
```

桌面流程把 src-tauri/tauri.rdp.generated.json 作为 --config 传给原有 Tauri 构建，并显式传入匹配宿主架构的 --target。生成配置保留 AI、技能、ConPTY 与 x64 的 winpty，附加 ashell-rdp。beforeBundleCommand 在上传前检查实际的主程序、同目录 Helper、私有依赖和 dist。Windows x64 在构建主程序前运行 `python scripts/rdp-portable.py prepare`，构建后运行 `python scripts/rdp-portable.py package`。嵌入键绑定提交、运行编号与尝试次数、Helper 清单和 Wasm 摘要。上传前执行上文的本机回环检查。ARM64 仍通过 `rdp-stage.py portable` 暂存并在解压后运行 `rdp-stage.py check`。两者均检查空输入和无效 IPC。仅本地 Windows 可以用 --reuse-sdk 复用已准备的 SDK，CI 禁止此选项。

### 普通 CI 的 RDP 检查

推送到 main、dev 或提交 PR 时，ci.yml 在 Linux 的 RDP 任务中使用 Node 24，先在仓库根目录运行 `npm ci` 安装 Vue 等依赖。测试直接导入 .ts 文件，并用 node:module 的 stripTypeScriptTypes 处理 Vue 脚本片段。测试路径从仓库根目录传给 Node，新增的 rdp*.test.mjs 会自动纳入。前端 lint、类型检查和构建仍在原有 npm ci 任务运行。轻量容器断言无需 Docker。

~~~bash
node --test "src/utils/__tests__/rdp*.test.mjs"
python3 scripts/rdp-container-test.py -v
python3 scripts/rdp-ci-layout.py -v
cd src-tauri
cargo test --lib --no-default-features --features server -- service::rdp:: --format pretty
~~~

Linux 保留 desktop 单测、fmt 和两组 Clippy 的 -D warnings。新增 server 测试覆盖整个 service::rdp 模块，包括文件快照的嵌套测试，并检查无头渲染用例确实通过。macos-15 使用 server 特性编译库和测试，覆盖 macOS 目录遍历分支。Windows ARM64 复用原生 Go 暂存包，编译 desktop 库测试并仅运行指定的私有模块路径测试。只为无关的 AI sidecar 创建占位文件。

资源路径单测用临时文件验证六个桌面目标的 Tauri 映射，包括 Windows 的私有模块、ConPTY 架构和 winpty 取舍、macOS Frameworks、Linux deb/rpm 私有库。它不验证实际安装包。普通 CI 没有逐一重建六套桌面发布包，双架构容器运行仍由 docker.yml 验证。

### 离线运行库验收

正式 Windows x64 和 ARM64 固定启用 WITH_NATIVE_SSPI。FreeRDP 3.35.0 的 core/credssp_auth.c 在默认路径调用 InitSecurityInterfaceEx(0)。WinPR 在原生接口初始化失败时可能退回内部实现，因此原生构建还比对系统 SSPI 函数表，期间不调用凭据函数。回环专用 SDK 关闭原生 SSPI，其 NLA 结果不能直接用于正式包。

Windows 仍需私有 legacy.dll。core/license.c 的 license_read_platform_challenge_packet 会经过 license_rc4_with_licenseKey，独立于 SSPI。正式 x64 包实测在未指定模块路径时原生 SSPI 和 default 可用，legacy 加载失败，WinPR 无法创建 RC4 上下文。把 OPENSSL_MODULES 仅设为子进程的私有目录后，三者均可用。这里只验证许可流程所需的库接口，未执行许可证交换或 NLA 登录。不得修改 TLS 策略、系统 OpenSSL 配置或用户环境。

**Windows 后端已接入私有模块路径。** src-tauri/src/service/rdp/ipc.rs 在能力检查和启动前调用 private_runtime，要求本地绝对路径、Helper 同目录的 ossl-modules/legacy.dll、匹配目标的 PE32+ DLL。拒绝重解析点和多硬链接文件。路径或模块校验失败会返回 RDP_RUNTIME_UNAVAILABLE。Helper 生命周期内保留文件句柄，env_clear 之后只为子进程设置 OPENSSL_MODULES。模块及 TLS 库的完整摘要由打包阶段核验。

Windows 可用同架构的可信暂存目录或解压目录复查。将 ASHELL_RDP_TEST_STAGE 设为该目录的绝对路径，在已准备桌面构建资源的 src-tauri 中执行以下命令。此测试只读校验路径和 PE，实际加载由 rdp-runtime.py 另行验证。不要省略精确筛选，其他忽略的测试可能需要硬件或专用环境。

~~~powershell
cargo test --locked --lib -- --ignored --exact service::rdp::tests::windows::runtime::rdp_runtime_extracted_bundle --format pretty
~~~

- Windows 从锁定的 UCRT64 或 CLANGARM64 OpenSSL 包提取模块，NSIS 和便携包均保留 ossl-modules/legacy.dll。模块作为第二个 PE 导入根检查。libcrypto、libssl 和模块另有按架构固定的 SHA-256，升级须从校验后的同一归档一起更新。
- Linux、macOS 和 Alpine 沿用 OpenSSL 3.5.6 的 shared no-module。该源码 providers/build.info 在 module 禁用且 legacy 启用时将其编入 libcrypto，crypto/provider_predefined.c 通过 STATIC_LEGACY 注册。无需外置模块或业务环境变量。原生检查把模块目录指向空目录，确认 WinPR 加载 default 和 legacy 并能取得 MD4、创建许可所需上下文。Linux 与 Alpine 核对 ldd 实际解析的私有库集合，macOS 递归核对 otool 的加载路径。
- helper 构建自动执行 scripts/rdp-runtime.py。该脚本先验证暂存包和 IPC，再编译临时目标程序，使用包内库副本、无开发 PATH 的环境验证 TLS 上下文及 WinPR。程序不随包交付。交叉模式只编译并检查架构。Windows ARM64、Linux、macOS 和 Alpine 原生结果以对应 runner 实跑为准。

复查已有 x64 包时，在独立 PowerShell 会话使用同批 SDK 和工具。将 STAGE 指向暂存目录或解压后的 AShell 目录，WORK 指向 helper 的 --work 目录。

~~~powershell
$env:CC = 'gcc'
$env:PATH = "$WORK\ucrt64\bin;$env:PATH"
python scripts/rdp-runtime.py "$STAGE" --sdk "$WORK\sdk" --deps "$WORK\ucrt64"
if ($LASTEXITCODE) { throw 'Runtime validation failed' }
~~~

Unix 复查使用 `python3 scripts/rdp-runtime.py "$STAGE" --sdk "$WORK/sdk" --deps "$WORK/sdk"`。单独执行 rdp-stage.py check 只覆盖清单、加载依赖和 IPC，不能代替运行库功能验收。

### Windows ARM64 的构建与验收

正式构建与 CI 使用 windows-11-arm。Python 通过 IsWow64Process2 读取系统架构。Windows 11 ARM 的 x64 兼容层运行 Python、CMake、Ninja、pkg-config、LLVM-MinGW 和锁定的 wasm-bindgen CLI。绑定输出是 wasm32。Go 1.25.1 必须是原生 arm64，目标编译器为 aarch64-w64-mingw32-clang，Rust 桌面目标为 aarch64-pc-windows-msvc。

LLVM-MinGW 使用官方 20261215 发布的 UCRT x86_64 宿主归档，SHA-256 固定在 rdp-build.py。CMake 将目标库、头文件和包的搜索根限定到 MSYS2 CLANGARM64。rdp-clangarm64.sha256 取自该仓库数据库，锁定 OpenSSL 4.1.1-3 和 zlib 1.4-3。交付目录包含 ashell-rdp.exe、libfreerdp-client3.dll、libfreerdp3.dll、libwinpr3.dll、libcrypto-4-arm64.dll、libssl-4-arm64.dll、libz-1.dll 和 ossl-modules/legacy.dll。逐层检查 PE 普通导入、延迟导入和 Machine（ARM64 为 0xAA64，x64 为 0x8664）。系统 DLL 由 Windows 提供，运行时动态加载的插件仍需实机验证。

从 Windows x64 的独立源码快照执行以下 PowerShell 命令。使用全新目录，勿与 x64 SDK 混用。复查同一 SDK 时可在 helper 命令追加 --reuse-sdk 并改用空暂存目录。

~~~powershell
$work = 'D:\tools\ashell-rdp-build\arm64-local'
New-Item -ItemType Directory -Path $work -ErrorAction Stop | Out-Null
$env:TEMP = $env:TMP = $work
$env:GOCACHE = "$work\gocache"
$env:GOPATH = "$work\go"
$env:GOMODCACHE = "$work\mod"
$env:GOENV = 'off'
python scripts/rdp-build.py helper --cross-arm64 --work $work --stage "$work\stage"
if ($LASTEXITCODE) { throw 'ARM64 build failed' }
python scripts/rdp-stage.py inspect-arm64 "$work\stage"
if ($LASTEXITCODE) { throw 'ARM64 PE validation failed' }
python scripts/rdp-arm64-test.py "$work\stage"
if ($LASTEXITCODE) { throw 'ARM64 regression failed' }
~~~

交叉模式只用 go test -c 生成 rdp.test.exe，同时生成真实 Helper。CI 禁用交叉模式和 inspect-arm64。原生 runner 按通用步骤运行 go test、无开发 PATH 的 EOF 与错误 IPC 检查，并生成 NSIS 资源覆盖。构建工作流沿用 Tauri 更新签名密钥，检查 NSIS 安装包旁的 .sig 文件及便携包解压结果。检查签名文件存在不能证明签名有效，也不涵盖 Authenticode。发布验收仍需在 ARM64 设备上验证更新签名、安装、启动及真实连接。

旧版本地手动构建继续使用原来的 Tauri 命令，不加载生成配置。当前版本的 workflow_dispatch 与标签构建都要求完整 RDP 组件。原生 ARM64 使用通用命令，不传 --cross-arm64。

### 无头镜像和独立 Web 归档

默认本地镜像 RDP=off。启用示例为 `RDP=on RDP_WORK=/tmp/ashell-web-sdk TARGET=x86_64-unknown-linux-musl bash scripts/build-server-image.sh`。ARM64 使用 aarch64-unknown-linux-musl。跨架构需要已经具备对应 buildx 执行能力。scripts/rdp-docker.sh 仅复制 Go/C 源码和构建、暂存、运行库验证脚本作为临时上下文，最终镜像仍只读取 docker/，不会读取仓库父目录。正式工作流强制 RDP=on。构建中断后不要手动复用旧的 docker/rdp。

独立 Web 包为 Actions 产物 ashell-web-<target>.tar.gz，包含 ashell-server、ashell-cli、app-ai、ashell-rdp、rdp-lib、许可证、清单和 dist。在对应 Alpine 环境安装 CA 证书、libgcc、libstdc++，解压保留可执行权限，运行 `python3 scripts/rdp-stage.py server "$STAGE"`。无头流程关闭 X11、Wayland、音频设备、FFmpeg、USB 和 GUI 客户端。Helper 使用软件 GDI。

容器以 UID 1000 运行。文件中转目录 /var/tmp/ashell-rdp 权限 0700。部署时单独挂载有限额的空间，例如 `--tmpfs /var/tmp/ashell-rdp:rw,noexec,nosuid,nodev,size=1g,uid=1000,gid=1000,mode=0700`，同时按容量设置 ASHELL_RDP_TOTAL_BYTES、ASHELL_RDP_SESSION_BYTES 和 ASHELL_RDP_FILE_BYTES。镜像自身不限制宿主文件系统容量。反向代理应允许 WebSocket Upgrade，检查连接空闲超时、流式上传下载及请求大小上限，确认 /rdp-wasm/rdp_web_bg.wasm 返回 application/wasm。以上需要运行环境实测。

### 双架构离线冒烟（OPS-01、AT-11）

docker.yml 在 linux/amd64、linux/arm64 原生 runner 上先执行已有的暂存检查，再将同一 docker/ 上下文构建为本地测试镜像。在上传归档和登录镜像仓库之前，分别运行镜像默认入口和新解压的 Web 包。任一检查失败即中止该架构任务。构建和依赖准备仍需要原有网络条件，离线限制适用于运行检查。

仅在已授权的本地 Linux Docker 环境运行。准备同批已加载的测试镜像和全新解压目录，目录须允许 UID 1000 读取和遍历。测试脚本固定连接本机 Unix socket，只挂载只读归档，不发布端口，不拉取镜像。容器随机命名，独立使用 128 MiB 的 /data、/tmp 和中转 tmpfs，禁用网络、日志、额外能力和根文件系统写入。结束时按本次创建的容器 ID 清理。镜像同时设置 ASHELL_FORCE_KEY_FILE 和当前后端读取的 ASHHELL_FORCE_KEY_FILE。

~~~bash
python3 scripts/rdp-container-test.py
# 在对应宿主选择一行，参数依次为目标、本地测试标签、解压目录
python3 scripts/rdp-container.py linux/amd64 ashell-rdp-check:amd64 "$EXTRACTED"
python3 scripts/rdp-container.py linux/arm64 ashell-rdp-check:arm64 "$EXTRACTED"
~~~

检查 /health、Wasm HTTP 200、application/wasm 和归档字节摘要，核对主程序、CLI、AI、Helper、私有库、CA、文件权限及实际 ldd 路径。检查显示环境、设备和进程映射。另以空环境启动空闲 Helper，终止后确认进程退出且服务仍健康。镜像收到 SIGTERM 须正常退出，再次启动须通过 HTTP 检查。独立包启动前放入两组临时租约，要求只回收归属匹配的合成残留。

本机脚本回归覆盖错误 MIME、重定向、摘要不符、缺库、串用系统库、图形依赖及启动失败清理。它不启动 Linux 服务。镜像重启使用全新 tmpfs，租约回收使用合成数据。真实会话断线与恢复时限、活动 Helper 崩溃、持久卷恢复、反向代理和大文件仍需独立验收。

### 发布前与回滚

在干净机验证安装包路径、文件权限、真实登录和断线清理。macOS 对解包后的 app 执行 `codesign --verify --deep --strict --verbose=2 AShell.app`，并在正式 Developer ID 签名流程中核对 `spctl --assess --type execute AShell.app` 与 `xcrun stapler validate AShell.app`。签名、公证和真实安装结果未通过前，不标记平台验收完成。

设置 ASHELL_RDP_ENABLED=0 禁止新连接，ASHELL_RDP_NATIVE=0 单独停用原生渲染，ASHELL_RDP_FILES_ENABLED=0 单独停用文件能力。先取回待处理文件并排空连接，再整体换回可识别 RDP 主机类型的上一个版本及其配套 Helper、库、前端与配置。检查 /health 和已有协议，避免单独替换共享库。

## Windows x64 隔离开发环境

在仓库根目录打开专用 PowerShell。脚本只设置当前进程的环境变量，关闭窗口即可退出。它使用本机已准备好的 `D:\tools\ashell-rdp-build`，不会下载工具或安装系统组件。

```powershell
. .\scripts\rdp-env.ps1
$root = 'D:\tools\ashell-rdp-build'
rustc -Vv
cargo -V
wasm-bindgen --version
pkg-config --modversion freerdp-client3 freerdp3 winpr3
pkg-config --exact-version=3.35.0 freerdp-client3 freerdp3 winpr3
if ($LASTEXITCODE) { throw 'FreeRDP SDK mismatch' }
```

## 验证工具链

本机 VS 18 Community 缺少 MSVC x64 链接器及 Windows SDK 库。使用 Rust 官方 GNU 工具链 1.100.1、wasm32-unknown-unknown 标准库、wasm-bindgen CLI 0.2.130、MSYS2 UCRT64 GCC 16.2.0 和现有 Go 1.25.1。UCRT64 必须排在 Rust 前面，否则 GCC 的 cc1 可能加载不兼容的 libwinpthread。Cargo 缓存和产物分别位于 cargo、target，Go 缓存位于 go-cache 和 go。

在独立目录复测，无需占用业务 crate 的构建锁。

```powershell
Push-Location "$root\smoke"
try {
    cargo check --locked
    cargo build --locked --target wasm32-unknown-unknown
    wasm-bindgen "$env:CARGO_TARGET_DIR\wasm32-unknown-unknown\debug\toolprobe.wasm" --target web --out-dir out
    node -e "if (!WebAssembly.validate(require('fs').readFileSync('out/toolprobe_bg.wasm'))) process.exit(1)"
} finally { Pop-Location }
```

实际 Web 构建使用上方锁定版本的命令。输出到工作副本的 public/rdp-wasm，随后由 Vite 复制到 dist。

## 构建和测试 Go 助手

```powershell
Push-Location crates/ashell-rdp
try {
    go test -count=1 -v ./...
    if ($LASTEXITCODE) { throw 'Go tests failed' }
    go build -trimpath -o "$root\helper\ashell-rdp.exe" .
    if ($LASTEXITCODE) { throw 'Go build failed' }
} finally { Pop-Location }
```

上述 go build 只生成可执行文件。开发联调请使用经 rdp-build.py helper 验证的完整暂存目录，保留同版六个根目录 DLL 和 ossl-modules/legacy.dll，再在启动父进程前设置 `$env:ASHELL_RDP_HELPER = "$STAGE\ashell-rdp.exe"`。单独验证空输入退出不能证明模块或认证可用。

## SDK 来源和重建

FreeRDP 官方 GitHub Release 3.35.0 的 freerdp-3.35.0.tar.gz 已核对 SHA-256，值为 `573106e98d0a5cc74d7321ac0966bc0a73a5e02f2c0acca72a2de30fbe39acb8`。本次取得的 MSYS2 UCRT64 数据库另有 3.34.2-1，未混用。Rust 组件按官方 stable.toml 校验，MSYS2 包按 ms.db 校验，wasm-bindgen 按官方 release 摘要校验。原始文件和构建日志都在隔离目录。

在已备好的源码和依赖上执行以下命令。MinGW 缺少 threads.h，用 __STDC_NO_THREADS__ 选择 WinPR 的 Windows 线程分支。关闭依赖 dlfcn.h 的 unwind、USB 重定向、FFmpeg 和 swscale。保留客户端公共库、DRDYNVC、DISP、CLIPRDR、RDPDR、DRIVE 和 RDPSND 空后端。

```powershell
Push-Location $root
try {
    cmake -S freerdp-3.35.0 -B build -G Ninja `
        -DUSE_UNWIND=OFF `
        -DCMAKE_C_FLAGS=-D__STDC_NO_THREADS__=1 `
        -DCHANNEL_URBDRC=OFF `
        -DWITH_SWSCALE=OFF `
        -DCMAKE_BUILD_TYPE=Release `
        -DCMAKE_INSTALL_PREFIX=D:/tools/ashell-rdp-build/sdk `
        -DCMAKE_PREFIX_PATH=D:/tools/ashell-rdp-build/ucrt64 `
        -DWITH_CLIENT=OFF `
        -DWITH_SERVER=OFF `
        -DWITH_SERVER_CHANNELS=OFF `
        -DWITH_SAMPLE=OFF `
        -DWITH_FFMPEG=OFF `
        -DWITH_MANPAGES=OFF `
        -DWITH_AAD=OFF `
        -DWITH_WINPR_JSON=OFF `
        -DWITH_OPENSSL=ON `
        -DBUILD_SHARED_LIBS=ON `
        -DWITH_CUPS=OFF `
        -DWITH_FUSE=OFF `
        -DWITH_SMARTCARD=OFF `
        -DWITH_PCSC=OFF `
        -DWITH_WEBVIEW=OFF `
        -DWITH_KRB5=OFF `
        -DWITH_OPUS=OFF
    if ($LASTEXITCODE) { throw 'Configure failed' }
    cmake --build build -j 12
    if ($LASTEXITCODE) { throw 'Compile failed' }
    cmake --install build
    if ($LASTEXITCODE) { throw 'SDK install failed' }
} finally { Pop-Location }
```

重建 SDK 后同步更新 helper 中的 DLL，再重新测试和构建助手。SDK 升级后按新的导入表核对依赖。
