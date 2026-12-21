# Web 与 Docker 的 RDP HTTPS 反向代理

适用于同源托管的 AShell Web 服务。代理只转发 HTTPS 和 WSS 到 Axum，RDP 连接由服务端 Helper 发起。以下配置是部署示例。本机实测使用隔离的 Node TLS 代理，未启动 Nginx、生产服务或容器。

## Windows x64 本机实测（2026-12-21）

**修复后复测**　`ops-proxy-e9608dbd` 的 6 个恢复场景和 6 次停服重启复测均通过。强停后由下次启动回收已登记的交换区及 Helper 临时目录。下文保留旧快照的失败记录。跨平台缺口见[验收记录](./rdp-acceptance.md)。

### 初次代理与文件测试（ops-proxy-5ce505cc）

在 [UI 隔离宿主](../scripts/test-rdp-ui-rust.mjs)的临时副本追加测试入口，使用随机密钥、临时 SQLite 和私有工作目录，调用真实 Rust build_router、鉴权、WebSocket、文件及限额服务。静态文件沿用 ServeDir。未调用生产配置初始化或系统钥匙串。复核路由、鉴权、处理器、RDP 服务和 Cargo.lock 共 23 个文件，均与当时的工作区一致。

[Node 测试代理](../scripts/rdp-proxy-test/proxy.mjs)与 Axum 都仅绑定 127.0.0.1 随机端口。客户端显式信任本次自签证书，校验 127.0.0.1，不使用系统代理。Rust 通过真实管道启动合成 IPC 子进程。仅在隔离交换区把上传结果复制到下载侧，模拟远端交回文件。没有发生 RDP 登录、RDPDR 传输或真实用户数据访问。

| 项目 | 本次观测 |
| --- | --- |
| 来源与权限 | 管理请求无令牌 401。带查询串、错误来源、无 Origin 且跨站、缺会话控制头均 403。WSS 缺 Origin 或端口不匹配 403。代理覆盖客户端传入的 http 协议头，同源 HTTPS 和 WSS 正常 |
| Wasm | HTTP 200，application/wasm，3,333,725 B，SHA-256 与暂存清单一致 |
| 大文件 | 8,388,731 B，64 KiB 分块。限速 PUT 1,742.80 ms，GET 125.66 ms。读到首个 64 KiB 时 Rust 下载仍在运行，已发送 1,114,112 B |
| WS 并发 | 上传至 1 MiB 后另起线程发送 refresh。收到第二张完整合成帧并写 ACK 用时 39.19 ms，随后查询 Rust 仍在上传，进度 1,376,256 B |
| 文件与目录 | `项目/二级/实测.bin` 与 `项目/二级/空.bin` 分别上传、取回。0 B 文件长度和摘要正确。明确确认目录快照后下载 ZIP 8,389,189 B，核对层级和两个成员的内容摘要 |
| 请求与限额 | 超 64 KiB JSON 被 Axum 拒绝，测试代理对声明超过 16 MiB 的请求直接拒绝，均为 413。声明 12 MiB + 1 B 的上传任务返回 400 RDP_FILE_QUOTA，未建任务。声明 1 B 实传 2 B 返回 400，任务失败，未发布文件 |
| 取消 | 4 MiB 的 PUT 到 1 MiB 时，独立 HTTPS 请求确认运行中且暂存文件存在。DELETE 取消后 PUT 返回 409，任务 canceled，私有目录树恢复原状 |
| 超时与回收 | 未发送 attach 的 WSS 在 5.010 秒关闭。声明 128 KiB、仅发送 64 KiB 的 PUT 在 60.011 秒返回 400 RDP_TRANSFER_TIMEOUT，任务失败，无残留。主动关闭会话后已确认交换区和 Helper 临时目录回收 |

上传源、交换区和取回文件的 SHA-256 均为 `ef89edbd6c35d80aaed08ec8af20cc0904ec16697e96e987f43852c8dc5ddb99`。上述时间是一次样本，含客户端分块处理和校验。慢传每块额外等待 12 ms。WS 指标只到脚本回 ACK，无浏览器或 GPU 呈现。未测生产代理、外网吞吐、完整 Web 发布包、Alpine 双架构、Linux 文件关闭通知和真实远端策略。

### 离线复现

在 Windows x64 仓库根目录执行。已有 PowerShell 7、Node 24、Python 3.14 和 websockets 16、Rust GNU 工具链及离线 crate、ConPTY 导入库、私有 provider 和带校验清单的 Wasm。工具根目录为 `D:/tools/ashell-rdp-build`，使用其中的 `ops-runtime/final`、`ops-runtime/sdkwork/ucrt64` 与 `ops/latest/public/rdp-wasm`。不接受上游地址或凭据参数。

~~~powershell
pwsh -NoProfile -File scripts/rdp-proxy-test/build.ps1
if ($LASTEXITCODE) { throw 'Build failed' }
# 填入上一步新建的专属目录短名，不复用历史证据目录。
$work = Read-Host 'ops-proxy-xxxxxxxx'
if ($work -cnotmatch '^ops-proxy-[0-9a-f]{8}$') { throw 'Invalid build name' }
python -B -u scripts/rdp-proxy-test/recovery.py $work
if ($LASTEXITCODE) { throw 'Recovery failed' }
# 额外重复三轮正常停服和强停。仅对同一专属测试宿主调用脚本内的场景函数。
python -B -u -c "import sys; sys.path.insert(0,'scripts/rdp-proxy-test'); import recovery as r; w=r.BASE/sys.argv[1]; [r.scenario(w,c) for _ in range(3) for c in ('stop','crash')]" $work
if ($LASTEXITCODE) { throw 'Repeat failed' }
python -B -u scripts/rdp-proxy-test/run.py $work --timeouts
if ($LASTEXITCODE) { throw 'File and timeout checks failed' }
~~~

[构建](../scripts/rdp-proxy-test/build.ps1)创建独立源码、缓存和 target。首次冷构建缺少 winpty-rs 所需的 ConPTY 导入库，已在私有缓存补入与仓库 DLL 匹配的本机文件并续编，复现脚本已包含此步骤。未安装 NuGet。隔离宿主替换用户目录后有一个未使用导入警告。[测试](../scripts/rdp-proxy-test/run.py)每次创建新临时目录，退出时回收子进程和目录。记录见本机 `ops-proxy-5ce505cc/build2.log` 与 `proxy.log`。

## AT-12 无头服务开关与缺件恢复（2026-12-21，全部待验）

[测试入口](../scripts/rdp-proxy-test/feature-flags.py)供 Windows x64 集中验收使用。仅做了用例编写和静态检查。本次没有构建、启动代理或运行用例。下列命令使用已有未注入夹具，验收新版本时需同时换成对应的可信构建名和独立保存的清单摘要。

```powershell
python -B -s -u scripts/rdp-proxy-test/feature-flags.py ops-proxy-9afeba05 87de2a98b637c81b09a0dc7489903cce1ea8e0c84afa9848be83e81e6ef73dbc
```

脚本复用 `interruption.prepare` 校验清单、源码、依赖和二进制，再复制运行文件。每组独占一个临时目录，在同一合成数据库上按默认基线、单项变更、显式恢复两个开关的顺序重启。只给 Axum 子进程传固定组合，不读取或修改用户开关。代理只使用 127.0.0.1。缺 Helper 时指定临时目录内不存在的 exe，保留宿主。缺模块时只在停服后移走临时副本的 `ossl-modules/legacy.dll`，恢复时移回并核对 SHA-256。

| 变更 | 预期能力及请求结果 |
| --- | --- |
| `ASHELL_RDP_ENABLED=0` | 不可用，带盘和无盘创建均返回 403，原因含 `RDP_DISABLED` |
| `ASHELL_RDP_FILES_ENABLED=0` | RDP 可用，文件和目录能力关闭。带盘创建、无盘会话列文件、列任务和计划上传均返回 403 `RDP_ACCESS_DENIED`。无盘会话仍须收帧和输入 |
| 缺 Helper | 不可用，两种创建均返回 400 `RDP_HELPER_UNAVAILABLE` |
| 缺私有模块 | 不可用，两种创建均返回 400 `RDP_RUNTIME_UNAVAILABLE` |

逐阶段检查 `/api/rdp/capabilities`、`/health` 和鉴权后的 `GET /api/hosts`。后者须回读原合成 SSH 和 RDP 记录。不可用时要求能力原因与创建错误消息完全一致，无渲染器和文件传输能力。按当前实现，`directoryDownload` 单独表示目录策略，总关或缺件时仍可能为真，不能据此判断可以下载。无头可用时只应宣告 `canvas2d`。所有成功会话须校验两帧像素、两次 ACK 及 Helper 收到中文和鼠标按下事件。基线与恢复还须上传并取回合成文件，核对内容。

预期证据位于 `D:/tools/ashell-rdp-build/ops-feature-flags-*/feature-flags.log`。逐组记录失败和位置，任一失败退出非零。检查会话关闭、Helper 退出、交换区、临时目录、租约及宿主和代理退出，删除临时运行目录，保留清单副本、夹具和日志。

**桌面待验**　`ASHELL_RDP_NATIVE` 的关闭、回退、重新启用及原生窗口呈现须在桌面宿主验证。干净设备安装、真实 Helper 加载与协议连接、其他协议实际通信和界面诊断也未覆盖。合成 IPC 不访问系统剪贴板。不能据此判定 AT-12 整项通过。

## AT-09 模拟 Windows 存储不足（2026-12-21，注入场景待验）

**已完成无注入对照，注入版首次构建失败。** 本节目录相对于 `D:/tools/ashell-rdp-build/`。调度调整前已运行的 `ops-storage-control-8bfbej8p/storage.log` 使用 `ops-proxy-9afeba05` 的已核验副本。上传 1,114,112 B 后保留原同名文件，目录快照返回 1,114,334 B ZIP，CRC 和解包内容正确。两场各一次连接，Helper 均退出 0，交换区、租约和临时目录清零。后续修改仅涉及故障取证和构建准备，未重跑。

`storage-fault-y8nxruiv/prepare.log` 记录核验对照清单 794 项并创建 `ops-proxy-c0344aa8`。其中 `control.json` 是原清单副本，`storage-fault.diff` 记录两处写入适配及计数器，SHA-256 为 `b147b412de673534af53d9f44cf746cd98d9ca367c915a2fc3315e7eb34f6f7e`。原 `map_err(storage_error)`、任务状态、错误归类和清理分支均保留。`build.log` 记录 winpty-rs 1.0.8 在 build.rs 第 516 行用 which 定位 winpty-agent 时出现 CannotFindBinaryPath，Cargo 退出 101，未产出可验收的注入宿主及最终清单。静态排查发现构建子进程缺 PATHEXT，已在脚本中显式设置 PATHEXT 和 ComSpec，修正效果待验。

### 集中验收复现步骤（尚未执行修正后的构建）

在 Windows x64 独占副本中使用下节相同离线工具链。只传可信对照构建名与预先保存的摘要。[构建入口](../scripts/rdp-proxy-test/storage-fault-build.py)重新核验并复制清单中的源码、离线包和 ConPTY 输入，复制索引到新私有缓存，独立 target，最多三路编译。新目录的 `storage-inputs.json` 记录编译前输入，成功后 `fixture.json` 记录二进制、源码、依赖、构建脚本和差异摘要。与对照清单共有的条目仅允许 files.rs、files/snapshot.rs 和 ui-router.exe 变化。不要在上次失败目录续编。

~~~powershell
$base = 'ops-proxy-9afeba05'
$sha = '87de2a98b637c81b09a0dc7489903cce1ea8e0c84afa9848be83e81e6ef73dbc'
python -B -s -u scripts/rdp-proxy-test/storage-fault.py control $base $sha
python -B -s -u scripts/rdp-proxy-test/storage-fault-build.py $base $sha
if ($LASTEXITCODE) { throw 'Storage fixture build failed' }
# 以下两项替换为构建成功后输出的目录名和清单摘要
python -B -s -u scripts/rdp-proxy-test/storage-fault.py fault '<ops-proxy-新编号>' '<fixture.json的SHA256>'
~~~

[验收脚本](../scripts/rdp-proxy-test/storage-fault.py)在 127.0.0.1 TLS 代理、真实 Axum 和合成 IPC 环境分别测试上传和 ZIP。专用适配器在已写入 1 MiB 有效内容后，于下一次写入返回 `std::io::Error::from_raw_os_error(112)`。上传先 flush，ZIP 逐块写入未压缩内容。使用私有运行目录标记同步，最多等待约 5 秒，期间核对仍在 running 的任务、临时文件真实前缀、共享区和取回列表。每次失败应无发布、无片段残留，GET 内容返回 409。撤去标记后原会话应能刷新并收到 ACK，新任务重试须验证原文件身份及摘要、同名保护、上传内容或 ZIP CRC 与字节，结束后检查租约和临时目录。

**待验的错误码风险**　预期 HTTP 400，消息前缀和 GET 任务的 errorCode 都为 `RDP_FILE_IO`。上传写入出错可能由 `Running::drop` 默认记录 `RDP_TRANSFER_INTERRUPTED`。ZIP 工作线程另有错误映射。脚本分别保存符合预期格式的原始响应体和去标识任务字段，在重试与回收后严格比较，任一不一致返回非零，另一场景仍会执行。尚无注入实测结果。模拟仅覆盖指定写入点，不能证明真实磁盘耗尽、延迟刷盘、配额、生产代理或真实 RDPDR 行为。

## AT-09 写入 ZIP 时取消及中断复测（2026-12-21）

**Windows x64 本机子项通过，AT-09 仍受限。** 本节路径相对于 `D:/tools/ashell-rdp-build/`。先冻结工作区 540 项，基线 `5a3c0ed47004cbc680c80d0f330af629fec71a78` 含未提交内容。`at09-bvr7zjzj/frozen.sha256` 为改动测试入口前的清单，SHA-256 为 `73808785469ce9b2b2981fddeeba5738f7da2dbec70802f98a01a101a9ec6932`。冻结副本只替换了两个构建脚本，实际版本见新构建的 `harness/`。核对了 Rust RDP 源码、HTTP 处理和 Cargo 输入。包含画布光标下行，未进行光标功能验收。

### 独立离线构建与复现

在独占源码副本的根目录使用独立 PowerShell。需预备本机 Rust GNU、UCRT64、Cargo 离线索引与包、ConPTY 文件、合成测试用 OpenSSL、Wasm、Python 和 Node。此次为 Rust/Cargo 1.100.1、GCC 16.2.0、Python 3.14.2、websockets 16.0、Node 24.11.1。执行[构建脚本](../scripts/rdp-proxy-test/build.ps1)时不传 `-Previous`，每次创建新目录、私有缓存和 target。第二步使用首条命令输出的目录名与独立保存的清单摘要。下例后两条命令使用本次构建，复建后两项参数都要替换。

~~~powershell
pwsh -NoProfile -File scripts/rdp-proxy-test/build.ps1
$fixture = 'ops-proxy-9afeba05'
$sha = '87de2a98b637c81b09a0dc7489903cce1ea8e0c84afa9848be83e81e6ef73dbc'
python -B -s -u scripts/rdp-proxy-test/snapshot-cancel.py $fixture $sha
python -B -s -u scripts/rdp-proxy-test/interruption.py $fixture $sha
~~~

`ops-proxy-9afeba05/build.log` 记录离线 dev 冷编译用时 13 分 37 秒，只有隔离配置未使用导入警告。`inputs.json` 记录编译前输入，构建后再次检查。`fixture.json` 共 794 项，含构建副本源码、构建脚本、Cargo.lock、私有缓存中 639 个 crate 包（含未用包）、ConPTY 输入、宿主和 DLL。宿主 `ui-router.exe` SHA-256 为 `4a0905f68c3d9603edeaa012e2eea0cb5b1dd32ae1c38b6403c3e8444bd887da`。测试先核对清单摘要和全部条目，再复制并校验运行文件，每次在新目录中启动。只使用自己构建并保存摘要的可信夹具。独立反例见 `at09-bvr7zjzj/negative.log`，错误摘要、宿主、ZIP 源码或依赖包均被拒绝。

### 写入中取消

[测试](../scripts/rdp-proxy-test/snapshot-cancel.py)使用 224 个 128 KiB 合成文件。独立线程 POST 确认目录快照，主线程以允许读、写、删除共享的只读句柄观察私有目录中新建的同一文件。确认长度增长且已达 1 MiB 后，从同一会话 GET 任务列表取得唯一的 running / snapshot 下载任务，随即 DELETE。此时任务的 bytesDone 仍为 0，bytesTotal 为空。写入证据取自文件长度。[write_archive](../src-tauri/src/service/rdp/files/snapshot.rs)逐块写入未压缩内容，原 POST 结束后同一句柄读到的最终长度必须小于 29,360,128 B 源数据总长。未修改写入代码，未加同步屏障。未观察到增长、错过写入阶段或长度已达源数据总长均判失败。

| 证据目录下的 cancel.log | 初次 → 增长后（B） | 发出 DELETE 前（B） | POST 结束后（B） |
| --- | ---: | ---: | ---: |
| `ops-snapshot-cancel-ngv1702n` | 1,180,188 → 1,311,311 | 2,229,172 | 3,017,586 |
| `ops-snapshot-cancel-2quzsgwm` | 0 → 1,049,065 | 2,032,513 | 4,788,710 |
| `ops-snapshot-cancel-zvpwwd2i` | 1,049,065 → 1,245,775 | 2,360,295 | 3,411,156 |

三轮 DELETE 都返回 canceled / snapshot，原 POST 和取消后 GET 内容均返回 409 RDP_FILE_NOT_READY。原任务保持取消，私有目录恢复基线，源文件身份、长度、修改时间及摘要均未变。原 Helper 仅连接一次，WSS 刷新收到完整帧和 ACK。同会话新任务重新打包 29,386,776 B，核对两个目录、224 个文件、每项 CRC 和 SHA-256。三份 ZIP 摘要均为 `d8a34f0c6b8fa41e2c284637ff396120044b343e938e6c1d54019cbbfa6d79f6`。关闭后 Helper 退出 0，交换区、临时目录、租约清零，私有运行目录移除。

### 同一新宿主的五项回归

`ops-interruption-hh02tr9d/interruption.log` 五项通过。PUT 写入 1 MiB 后只断 HTTP，任务 failed 并可重传。主动断开会话和合成 Helper 退出 73 时，在途 PUT 均返回 409。单文件和已生成 ZIP 的 GET 各读 64 KiB 后关闭，Rust 分别从 1,310,720 和 1,179,648 B 进展到 1,703,936 B 后失败，均重试成功。小文件对照仍出现后端已完成而客户端只读一半。所有场景回收检查通过。无参数 `interruption.py` 仍走下方旧版固定摘要，另跑 `ops-interruption-dnc4tbto/interruption.log` 五项通过。

仅本机 127.0.0.1 TLS、Axum、合成 Helper 及合成文件。未验证真实 RDPDR、真实 Helper 崩溃、生产代理、浏览器落盘、磁盘满、物理断网或其他平台。

## AT-09 历史传输中断（2026-12-21，ops-proxy-5b4d9a86）

**Windows x64 本机子项通过，AT-09 仍受限。** 从仓库根执行 `python -B -s -u scripts/rdp-proxy-test/interruption.py`。本次使用 Python 3.14.2、websockets 16.0 和 Node 24.11.1。[入口](../scripts/rdp-proxy-test/interruption.py)逐项核对 `D:/tools/ashell-rdp-build/ops-proxy-5b4d9a86/` 的 28 个清单输入及固定的宿主、DLL、隔离配置摘要。每次复制到新的独占目录，每个场景重新创建临时数据库、证书、127.0.0.1 端口、合成身份和 Helper。原始快照只读。无需重新构建、断网或写满磁盘。

| 核对项 | SHA-256 |
| --- | --- |
| recovery.sha256 | `be4d0b6d91128c12fe1af609f9f3da7226f426697ae3fd4f06f8d5064b846221` |
| ui-router.exe | `6727dddc78c8cf4ddebc65c914a62fb7086b665165717b7192fd68762ea36ef7` |
| files.rs | `eba75eacdd2eefbb1e16aad31769acd8acf69a4f54f19af93fbae084b4e9f6a0` |
| storage.rs | `aeeb420fdfb2a6272b6546f48333f95971626ebf8012370c1921cc4fe27425d0` |

与验收时工作区对照，文件、存储、ZIP 快照、清理及 HTTP 处理代码摘要一致。flow、handover、ipc、mod、native、protocol 和 tests 的 Rust 源文件有变化，结果仅适用于上述宿主。

**最终日志**位于 `D:/tools/ashell-rdp-build/ops-interruption-nuqsghxx/interruption.log`，退出码 0，五项均通过。三个 PUT 均先上传 65,536 B 同名对照，再向新任务发送 1,048,576 / 10,485,883 B。中断前确认任务为 running，仅共享区外多一个临时文件，上传区原文件身份、长度、修改时间、摘要和取回列表未变。

| 操作 | 客户端、Rust 任务和 Helper 观测 |
| --- | --- |
| 仅关闭 PUT 连接 | Rust 在 1,048,576 B 标为 failed，错误码 RDP_TRANSFER_INTERRUPTED。无 placedPath，取该任务内容返回 409，临时片段消失。同会话新任务重传成功，placedPath 带八位前缀，原同名文件未被覆盖 |
| PUT 中 DELETE 会话 | Helper 退出 0，WSS 收到 closed。在途 PUT 收到 409 RDP_FILE_NOT_READY |
| PUT 中合成 Helper 异常退出 | 核对临时 PID 标记及进程映像后，使用夹具内部 IPC 指令让其自行退出 73。WSS 收到 RDP_HELPER_EXITED 和 closed，在途 PUT 收到相同的 409 |
| 单文件 GET 读 65,536 B 后关闭 | 总长 10,485,883 B，客户端关闭前 Rust 为 running，已处理 1,507,328 B，最终同一字节数 failed |
| 已生成的目录 ZIP 读 65,536 B 后关闭 | 总长 10,486,223 B，关闭前 Rust 为 running，已处理 1,376,256 B，最终在 1,703,936 B 标为 failed。重试核对中文层级、CRC 与文件摘要 |

两项中断 GET 均报告 RDP_TRANSFER_INTERRUPTED。三个仅中断 HTTP 的场景均保留原 Helper、两份租约和 WSS，刷新得到第二张完整帧，Helper 记录 ACK。新任务从头重试，旧任务仍为 failed。重传及两次取回的内容 SHA-256 均为 `fd0ac634112335fca172a1b09b15fd9d4dfcd71fa527edc995c1b840b75d9428`。全部场景仅一次 connect，源文件未变。会话关闭后任务及取票均返回 403，无法直接读取关闭时的任务终态。宿主停止前实查交换区、Helper 临时目录和租约均为零，退出后移除私有运行目录。

**代理与缓冲**　[观察脚本](../scripts/rdp-proxy-test/interruption.mjs)只记录内容请求关闭时的完成标志。downstream 依次为客户端请求收齐、代理响应写完，upstream 依次为代理请求写完、上游响应收齐。两侧在 PUT 断流时均为 0/0，会话关闭或 Helper 退出时均为 0/1，GET 断流时均为 1/0。重试均为 1/1。另测 131,072 B 小文件，客户端仅读 65,536 B，等代理两侧均为 1/1 后关连接，Rust 已为 completed / sentToBrowser，关闭后状态不变。此状态只证明后端交出完整响应，无法证明客户端读完或保存成功。

**调试记录**　同一根目录的 `ops-interruption-yxw5fglc/interruption.log` 保留初次 GET 连接所有权错误及截断 PUT 缺少上游关闭事件的失败。`ops-interruption-6nq0c0gz/interruption.log` 已修正 GET，PUT 观察仍失败。改在 Node 创建上游请求时注册监听后，`ops-interruption-ndcffrut/interruption.log` 五项通过，最终轮另加小文件对照。未测 ZIP 生成途中取消、真实 RDPDR、真实 Helper 崩溃、物理断网、磁盘满、浏览器落盘及生产代理。

## 同名路径和恢复复测

2026-12-21，Windows x64，以下目录均在 `D:/tools/ashell-rdp-build/`。本轮使用本机 TLS 代理、Axum 和合成 IPC。与下文旧快照分开计数，不覆盖真实 RDPDR、浏览器自动恢复或生产部署。

- [同名上传](../scripts/rdp-proxy-test/collision.py)的 `ops-collision-dmgnfpyu/collision.log` 使用 `ops-proxy-5b4d9a86` 宿主副本。A1 保留 `项目/中文二级/同名.bin`，A2 和并发 A3、A4 分别加前缀 `0c4e8c04-`、`d3a91667-`、`32759cf4-`。每份 2,097,275 B，PUT 响应及 GET 任务列表的 `placedPath` 均匹配实际文件。A5 取消返回 409，A6 超出声明长度返回 400，原四份文件身份和摘要不变。并存会话 B1 仍可用原名。关闭 A 后 B 保留，最终交换区、租约、临时目录清零，`placedPath failures: 0`。复现时执行 `python -B -u scripts/rdp-proxy-test/collision.py <自己的ops-proxy快照名>`。
- [恢复](../scripts/rdp-proxy-test/recovery.py)的 `ops-proxy-5b4d9a86/resume-recovery.log` 六场景均通过。断线后同一 Helper 在 5.067 秒返回完整帧，5.092 秒确认输入。主动断开及 Helper 异常退出 73 后均清理。正常停服即时清理，强停时仍有残留，重启后清零。两种重启均拒绝旧 SID，保留未登记对照。过期场景 29.805 秒仍保留文件和进程，30.225 秒拒绝新取票及未过期票据接入，30.226 秒完成回收。
- [文件](../scripts/rdp-proxy-test/run.py)的 `ops-proxy-5b4d9a86/resume-files.log` 通过 8,388,731 B 往返、空文件、中文目录 ZIP、限额、超长请求和取消检查。上传中 WSS 刷新至 ACK 为 31.4 ms，未 attach 连接 5.001 秒关闭，停传 PUT 在 60.01 秒返回 400 和 `RDP_TRANSFER_TIMEOUT`，无残留。

## SES-05 与 AT-11 恢复复测

### 修复后（ops-proxy-e9608dbd）

证据根目录为 `D:/tools/ashell-rdp-build/`。本节代理日志位于 `ops-proxy-e9608dbd/`。`ses05-build-check.log` 记录宿主重新编译、可执行文件摘要变更和 24 个共享输入核对。`ses05-recovery-final.log` 对应的 27 项源码清单 SHA-256 为 `249458bf47f358808b6fd421cc71cfb0206c7121012e157bd885320261ad89c0`。本轮使用真实 Axum、SQLite、HTTPS/WSS 与合成 IPC。正常停服通过私有 stdin 触发，强停仅终止测试宿主。每个场景使用新的临时根，场景内重启沿用同一数据库、密钥和临时根。

**6 个场景均通过**。每个场景先上传 65,537 B，检查 1 个交换区、1 个 Helper 临时目录和 2 份独立租约，核对各自的归属标记。下表单位为秒，断线场景从断线计时，停服和重启分别计时。时间包括脚本检查开销。

| 场景 | 修复后的观测 |
| --- | --- |
| 断线恢复 | 5.036 取票，5.130 收到完整帧，5.180 确认输入。原 Helper、文件和任务保留。随后断开，0.039 确认回收 |
| 主动断开 | 0.037 确认 Helper 退出码 0，两类目录和租约清除 |
| Helper 异常 | 退出码 73，收到 `RDP_HELPER_EXITED` 和 `closed`，0.030 确认回收 |
| 正常停服 | 0.052 确认 Helper 退出码 0，重启前已清除登记目录和租约。重启复查 0.338 |
| 强停宿主 | 0.036 确认 Helper 退出码 0，文件、目录和两份租约此时仍在。重启复查 0.338，旧文件及临时标记消失 |
| 超过保留期 | 28.027 取票，29.803 进程和文件仍在，30.223 确认新取票及未过期票据接入均被拒绝，30.224 确认回收 |

**另做 6 次重启**。`ses05-repeat.log` 中正常停服和强停各重复 3 次，重启复查分别为 0.441、0.369、0.428 秒及 0.440、0.380、0.668 秒。连同上表共 8 次重启，旧会话均失效。每次都保留了两个未登记的同前缀对照目录、内容及 `.owner`，扣除对照后交换区、租约、Helper 临时目录计数均为 0。只有归属匹配且可取得锁的登记项才允许清理，禁止按前缀批量删除。见[回收实现](../src-tauri/src/service/rdp/cleanup.rs)。

**文件及超时回归**。`ses05-files-final.log` 记录 Wasm MIME、来源、鉴权、限额、超长请求及取消检查通过。8,388,731 B 的 PUT 和 GET 分别为 1,743.86 和 147.95 ms，摘要与初测一致。上传中 WSS 刷新至脚本回 ACK 为 42.85 ms。空文件及中文目录 ZIP（8,389,189 B）核对通过。未 attach 的 WSS 在 5.016 秒关闭，停传 PUT 在 60.015 秒返回 `RDP_TRANSFER_TIMEOUT`，无残留。下载源仍由夹具复制，真实 RDPDR 数据另见[回环记录](./rdp-loopback.md)。

**独立 Rust 测试**。`target-backend/ses05-desktop-final.log` 和 `target-backend/ses05-server-final.log` 分别记录筛选后的 55 项和 51 项通过，均无失败。覆盖无交换盘时的独立临时目录租约、持锁时跳过清理、重复恢复、归属不符、链接及根目录被替换等边界。该组与代理宿主分开取证。正式服务包、真实 Helper 崩溃内容、浏览器自动恢复和两种无头容器仍待验证。

### 历史失败（ops-proxy-75767bc6，修复前）

[恢复脚本](../scripts/rdp-proxy-test/recovery.py)需要重新构建的[隔离宿主](../scripts/rdp-proxy-test/build.mjs)。当时构建加 `-Previous ops-proxy-5ce505cc` 仅复用上一批专属 target 和离线输入，生成新快照 `ops-proxy-75767bc6`。每个场景有新 SQLite、密钥、临时根和随机端口。场景内重启沿用同一库、密钥和临时根，重新启动代理与宿主。入口按 [server.rs](../src-tauri/src/server.rs) 调用 recover 和 shutdown，用私有 stdin 代替系统信号。强停仅使用本次启动的宿主进程句柄。合成 Helper 的 PID 写在自己的临时目录内，脚本核对映像路径后持有只查询及等待的进程句柄。

脚本直接中断 WSS 底层连接，按客户端单调时钟计时。通过原控制权请求新票据，核对原 SID、视图、代次、完整帧头和全部 640×360 像素，ACK 后检查合成输入抵达。每次上传 65,537 字节，检查文件标识与摘要、任务和一次 connect。断线期间查询任务返回 403。过期场景在第 28 秒签发 15 秒票据，跨过第 30 秒后同时检查该票据和新票据申请。回收时间包括客户端检查耗时，目录轮询间隔约 25 ms。

| 场景 | Windows x64 单次观测（秒） |
| --- | --- |
| 恢复 | 5.036 取票，5.086 收到第二张完整帧，5.098 确认中文输入。原进程句柄仍存活，原文件、任务不变，仅一次连接和证书决定 |
| 超时 | 28.031 取票，29.802 确认进程和文件仍在。30.215 确认旧控制权取票返回 403，未过期票据接入时 WSS 关闭。30.216 确认 Helper 退出码 0，交换区、租约和 Helper 临时目录均清除 |
| 独立主动断开 | DELETE 后收到 closed，0.042 确认 Helper 退出码 0，交换区、租约和 Helper 临时目录均清除 |
| Helper 异常 | 合成子进程自行退出码 73，WSS 依次收到 RDP_HELPER_EXITED 和 closed，0.030 确认回收。宿主仍可查询能力，旧会话拒绝恢复 |
| 正常停服 | 0.102 确认宿主正常退出、Helper 退出码 1，目录和租约均清除。重启及复查 0.876，旧会话失效。仅确认回收，未证明 Helper 优雅退出 |
| 强停宿主 | 0.029 确认 Helper 退出码 0，交换区、上传文件、租约和 Helper 临时目录仍在。重启及复查 0.395，旧会话失效，交换区、文件和租约清除，**仍有 1 个 Helper 临时目录及测试标记** |

旧快照的两种重启均保留无租约的同名模式对照目录。当时启动恢复只处理交换区租约，Helper 临时目录依赖 TempDir 析构，强停后未纳入恢复路径。未测真实 Helper 会留下哪些内容。测试框架记录残留后清除自己的临时根，脚本最终返回非零。禁止以目录名前缀批量清理。

证据在 `ops-proxy-75767bc6` 的 `build.log`、`recovery4.log` 和 `recovery.sha256`。27 项清单 SHA-256 为 `c08c0e7d586de6d336f7813af80bc8009cd5c66e2d5d8aea446de3851004a62d`。快照含通道状态代码，未含采样后 handover.rs 的交接队列检查和 tests/windows/runtime.rs 更新。前三轮同步客户端偶发在 WSS 握手超时，见 recovery.log、recovery2.log 和 recovery3.log。上表为改用 asyncio 单事件循环后的一轮，未确定先前超时根因。共用该客户端后复跑见 `recovery5.log`，5.089 秒恢复完整帧，30.214 秒确认超时回收，两轮均仅强停残留一项失败。原文件脚本含超时回归通过，见 `files-regression2.log`。真实 Axum 配合合成 IPC，仅覆盖本机服务端生命周期，未覆盖浏览器自动恢复、真实远端登录、正式服务包或容器。

## 入口与信任边界

1. 独立 Web 使用[同一批构建](./rdp-build.md)的 server、Helper、私有库和 dist。单机示例为 `ashell-server --bind 127.0.0.1:8090 --dist ./dist`，同机代理时为服务设置 `ASHELL_RDP_TRUSTED_PROXY=127.0.0.1`。上游端口限代理访问。会话、控制权和票据在进程内，HTTP 与 WSS 必须到同一服务实例。
2. Docker 使用 `RDP=on` 构建的镜像。示例为代理和服务在同一私有网络，给代理固定地址 `172.30.0.2`，仅代理发布 HTTPS。上游改为 `ashell:8090`，服务设置 `ASHELL_RDP_TRUSTED_PROXY=172.30.0.2`。若经过端口映射或 NAT，配置的是 Axum 套接字看到的**直接对端 IP**。不要照搬示例地址或把浏览器地址当成代理。
3. [来源检查](../src-tauri/src/middleware/auth.rs)只解析单个 IP，未设置时仅信任回环。代理覆盖 `X-Forwarded-Proto: https`，保留原始 Host 和 Origin，含非默认端口。WSS 必须带与 Host 相同的 HTTPS Origin。普通请求缺 Origin 时仅接受缺少 Sec-Fetch-Site 或值为 same-origin。不能在代理里伪造 Origin，不能依赖 X-Forwarded-For。所有 RDP 路径拒绝查询串，响应标记 no-store。
4. [管理接口](../src-tauri/src/routers/mod.rs)用 Authorization Bearer 或 X-Auth-Token，已有会话的文件、票据、共享和关闭操作另需当前 X-RDP-Control。WSS 连接 `/api/rdp/stream`，升级后 5 秒内首条文本发送 attach、一次性 ticket 和 viewId。首条消息最多 1,024 字节，票据有效期 15 秒。不要将密钥、票据、控制令牌放 URL 或日志。

## Nginx 示例

下面放在 http 上下文。替换域名、证书和上游，示例只接受标准 HTTPS 端口的指定 Host。若公网使用非默认端口，同步修改监听和 Host 白名单。保留其他业务原有的代理规则及限额，特别是非 RDP 上传。

~~~nginx
map $http_upgrade $ashell_connection {
    default upgrade;
    ''      close;
}
upstream ashell_backend {
    server 127.0.0.1:8090;
}
server {
    listen 443 ssl;
    server_name ashell.example.org;
    ssl_certificate     /etc/nginx/tls/fullchain.pem;
    ssl_certificate_key /etc/nginx/tls/privkey.pem;
    if ($http_host != "ashell.example.org") { return 421; }

    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto https;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection $ashell_connection;
    proxy_connect_timeout 5s;
    proxy_read_timeout 1h;
    proxy_send_timeout 90s;

    location ^~ /api/rdp/ {
        access_log off;
        client_max_body_size 256m;
        client_body_timeout 65s;
        send_timeout 90s;
        proxy_request_buffering off;
        proxy_buffering off;
        proxy_cache off;
        proxy_next_upstream off;
        proxy_pass http://ashell_backend;
    }
    location / {
        proxy_pass http://ashell_backend;
    }
}
~~~

不重写路径，不给 WS、创建任务和上传加自动重试。超时示例按空闲间隔设置，长时间静止应结合中间层空闲策略验证。后端单次 WS 发送超时 10 秒，断线保留期 30 秒。[上传](../src-tauri/src/service/rdp/files.rs)等下一块数据最多 60 秒。即使代理放宽超时也不能延长这些后端时限。

[路由](../src-tauri/src/routers/mod.rs)对 RDP 的 JSON 提取设 64 KiB 上限。[内容 PUT](../src-tauri/src/handlers/rdp.rs)直接读原始 Body，先建上传任务再流式发送文件字节，不包 JSON 或 multipart。任务声明大小、实际累计长度、会话空间均受检查。GET 内容是 attachment，后端每次最多读 64 KiB。代理应允许指定文件上限，示例 256 MiB 对应默认单文件上限。代理过小可在到达 Rust 前返回 413。静态文件由[服务](../src-tauri/src/server.rs)的 ServeDir 提供。检查同源 `/rdp-wasm/rdp_web_bg.wasm` 返回 200、`application/wasm` 且字节匹配同批 SHA256SUMS，避免 SPA 回退返回 HTML。

## 私有空间、关闭与回退

- 独立服务把 TMPDIR 指向服务账户独占的 0700 目录，使用有配额的文件系统。Docker 的 [RDP 镜像](../docker/Dockerfile)使用 UID 1000，持久数据卷 /data 与临时区分离。例如挂载 `--tmpfs /var/tmp/ashell-rdp:rw,noexec,nosuid,nodev,size=1g,uid=1000,gid=1000,mode=0700`，配合 `ASHELL_RDP_TOTAL_BYTES=536870912`、`ASHELL_RDP_SESSION_BYTES=67108864`、`ASHELL_RDP_FILE_BYTES=12582912`。为快照、下载、临时写入和其他临时文件留余量。不要把共享区或数据库当作静态资源。
- 默认总额 8 GiB，会话 1 GiB，单文件 256 MiB，文件数配置 `ASHELL_RDP_FILES` 默认 512。正整数配置只能下调，越界或零会回到默认值。有效会话额度取配置与总额除以 8 的较小值，单文件再受会话额度约束。每会话最多 2 个运行中任务。用 capabilities 核对实际值。可用 `ASHELL_RDP_ALLOWED_TARGETS` 约束目标 host:port 列表。
- 关闭前先在代理停止新建会话，保留已有会话的内容和控制路径，取回文件、取消未完成任务、断开并确认进程和临时区回收。重启时可设置 `ASHELL_RDP_ENABLED=0` 禁止新连接，或 `ASHELL_RDP_FILES_ENABLED=0` 单独关闭文件能力。环境变量不是热切换。回退同版 server、Helper、运行库、dist 和配置，保留能识别 RDP 的版本。复查 /health、已有协议和能力状态，再恢复入口。
