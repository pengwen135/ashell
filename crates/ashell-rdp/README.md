# ashell-rdp

每个会话启动一个无参数子进程。Go 标准库负责私有管道、证书检查、输入状态、画面分块和 PNG 编码。`bridge.c`、`channels.c` 通过 cgo 直接使用 FreeRDP 3 的客户端库、软件 GDI 和 WinPR。进程无需桌面环境、显示服务或 GPU。构建时不下载 Go 第三方模块。

## 构建

在当前目录执行。接口基线是 FreeRDP 和 WinPR 3.35.0，同一架构、同一版本、同一套编译配置。需要 Go 1.25 或以上、支持 cgo 的 C 编译器、pkg-config 及系统 CA 证书。SDK 需提供 `freerdp-client3`、`freerdp3`、`winpr3` 的头文件、链接库及对应 `.pc` 文件。应包含客户端通道 DRDYNVC、DISP、CLIPRDR、RDPDR、DRIVE 和 FreeRDP 的 RDPSND 空后端。运行时须带齐该构建的 TLS、WinPR、FreeRDP 和插件依赖。

Linux 和 macOS 可使用以下命令。macOS 需使用匹配目标架构的 Clang。Alpine 需在对应 musl 环境构建。

```sh
export CGO_ENABLED=1
pkg-config --modversion freerdp-client3 freerdp3 winpr3
pkg-config --exact-version=3.35.0 freerdp-client3 freerdp3 winpr3 || exit 1
go test -count=1 ./...
go build -trimpath -o ashell-rdp .
```

Windows 请使用可供 cgo 调用的 MinGW-w64 GCC 或 LLVM-MinGW 及匹配的导入库。PowerShell 示例假定工具已经在 PATH，`PKG_CONFIG_PATH` 已指向相应 SDK 的 pkgconfig 目录。

```powershell
$env:CGO_ENABLED = "1"
$env:CC = "gcc"
pkg-config --modversion freerdp-client3 freerdp3 winpr3
pkg-config --exact-version=3.35.0 freerdp-client3 freerdp3 winpr3
if ($LASTEXITCODE -ne 0) { throw "FreeRDP SDK version mismatch" }
go test -count=1 ./...
if ($LASTEXITCODE -ne 0) { throw "Tests failed" }
go build -trimpath -o ashell-rdp.exe .
```

父进程会清理继承环境。部署时在父程序旁放置 `ashell-rdp` 或 `ashell-rdp.exe`，确保不依靠开发环境的 PATH、LD_LIBRARY_PATH 或 DYLD_LIBRARY_PATH 即可加载依赖。Windows 在 helper 同目录部署经打包校验的 `ossl-modules/legacy.dll`。Rust 启动前核对本地绝对路径、普通文件、重解析点、硬链接、PE DLL 标记与目标架构，保持路径句柄直到 helper 退出。依赖缺失或校验失败返回 `RDP_RUNTIME_UNAVAILABLE`。清空继承环境后仅为该子进程设置私有 `OPENSSL_MODULES`，不得依赖系统模块。macOS 需校验运行库路径和签名。开发时可在**父进程**环境设置 `ASHELL_RDP_HELPER` 的绝对路径。禁止从请求指定可执行文件、凭据参数、附加通道或共享目录。

## 运行契约

* stdin/stdout 均为 `u32le(1 + payload长度) | u8 kind | payload`。kind 1 是 UTF-8 JSON，仅含 `type` 和 `payload`，最大 1 MiB。kind 2 只出现在 stdout。未传入命令行参数时才会启动。协议错误、超限或断管终止进程。正常退出尝试发出 `closed`。
* 首包 `connect` 由父进程构造，字段为 `host, port, username, domain, password, width, height, textClipboard, fileClipboard` 以及可选 `drivePath` 和成对的 `textToRemote, textFromRemote`。拒绝未知字段、重复字段和空密码。禁止把全局令牌、Web 凭据、视图票据传给子进程。FreeRDP 日志关闭，错误消息为固定文案。
* 父进程提供独立的绝对路径 `ASHELL_RDP_SCRATCH`。Helper 创建私有主目录、AppData 和配置、许可证子目录，Windows 上还校验 WinPR 实际解析的目录。初始化前指定 HomePath、ConfigPath 和 LicenseStorePath，拒绝使用用户配置。会话结束时清理。
* 只允许 NLA，TLS 最低 1.2。`TlsSecurity=FALSE` 关闭单独的 TLS 登录回退。按实际协商的 PROTOCOL_HYBRID、认证状态、证书回调和 FreeRDP 激活结果决定是否初始化桌面。拒绝服务器重定向，不自动循环登录。
* 外部证书回调交付 PEM 链。每次都发 `certificate` 等待父进程在 120 秒内答复。添加叶证书有效期 `validFrom`、`validTo`（UTC RFC3339）与 `pinEligible`。系统链有效或自签叶签名有效，还须通过主机名、时间、服务端用途等检查才有资格复用指纹。严重解析错误直接拒绝。Helper 无本地信任库。
* Rust 只在持权视图在线、证书未变、时间有效且主机、端口、SHA-256 指纹均匹配此前明确记住的记录时自动答复。证书变化、期限异常或旧版缺少校验字段时须人工确认。仅本次不写记录。明确记住且证书合格时，等到 `ready` 才保存或更新。
* `ready` 和 `resize` 报告实际桌面尺寸。Windows x64/arm64 的 `ready` 另含私有协商字段 `sharedFrames: 1`。每边 200–8192，总像素上限 16,777,216。DISP 收到能力后才发送单显示器布局，防抖 300 ms，宽度向下对齐到偶数。`refresh` 直接重发已绘制的桌面。`disconnect`、EOF 和写管道失败可中止等待证书或连接。父进程仍应保留超时回收兜底。
* 二进制帧是六个小端 u32 `1, epoch, seq, baseSeq, full, partCount`，随后重复 `x, y, width, height, codec, byteLength, bytes`。采用 128×128 分块，按 GDI 实际 stride 读取 RGBX32，将 alpha 设为 255。PNG 更小时使用 codec 1，否则使用 RGBA8 的 codec 0。首批和重建后发送全量，baseSeq 为 0。ACK 只含 seq，故重建不重置序号。最多一批等待 ACK，等待期间记录变更块，编码与写管道独立于协议线程。
* 首次全量 ACK 之前和重建期间拦截普通输入。支持 `key`、`mouse`、`text`、`releaseAll`。失焦由父进程发送 `releaseAll`，连接进程释放已按下的扫描码和鼠标键。中文按 UTF-16 单元发送，父进程只交付输入法最终提交内容。
* `textClipboard` 等于两个方向开关的逻辑或。只向获准方向提供 CF_UNICODETEXT。旧父进程只传总开关时沿用双向授权。旧 helper 拒绝未知字段，单向授权必须配套新版 helper，禁止降级重试。限制 UTF-8 文本 128 KiB，过滤回环。文件剪贴板另行协商，见 FIL-03 小节。不会借用文本或目录权限传剪贴板文件。
* `drivePath` 缺省时不添加交换区设备。启用时只接受父进程新建的 `ashell-rdp-<随机串>/share`，顶层只能有「上传」和「下载」。启动前检查链接、重解析点和目录结构。只将 share 注册为 `\\tsclient\AShell`。父进程负责目录生命周期、配额和文件发布。运行期逐次文件访问由 FreeRDP DRIVE 插件处理，尚未验证所有平台的目录替换和越界防护。内置插件未向这里暴露文件关闭回调，本进程不会用静止时间伪造 `fileReady`。Linux 的关闭写入事件和 Windows 的独占打开由父进程处理，macOS 仍需接入可靠的关闭通知。

## FIL-01/05 额外目录映射私有协议 v1 与 v2

只限同一受信任 Rust 父进程与单会话 Helper 的 kind 1 管道。只读保持 v1。受限新建文件使用独立 v2，尚待统一构建验收。授权来自 Rust 可信主窗选择、真实主机复核和首次 attach 前原子绑定。不得把下述私有包、原路径、引用或数据透传给 HTTP、WS、JS、日志。无需为映射打开交换区、文本或文件剪贴板。

### 握手、状态与撤销

* 无绑定时省略 `connect.payload.directoryMapping`，旧版 `ready`、`capabilities` 和原设备行为不变。绑定完成后才增加严格对象 `directoryMapping:{"version":1,"epoch":7,"mode":"readOnly","remoteName":"AShellDir"}`。示例 7 由父进程替换为本次正 u32 租约，独立于帧和剪贴板，始终与本次子进程关联。不要传 mappingId、原目录、路径、文件描述符或凭据。v1 不接受读写模式。重复字段、额外字段、null、错误类型及不支持所选版本的旧 Helper 均不兼容，禁止自动重试或降级。
* `ready.payload.directoryMapping` 必须逐项原样回显，缺失或不匹配立即断供并关闭。回显仅确认 Helper 选择了该私有协议及独立设备配置。远端允许必须另等真实设备回复。映射状态和请求有独立有界队列，控制和帧优先，沿用同一 stdout 写者。
* Helper 发 `directoryMappingState {epoch,state,retired}`。初始 `unknown`，完整设备公告匹配后 `negotiating`，对应 ID 的成功回复为 `allowed`，失败为 `denied`。首份快照可能已包含最新状态。只有当前 epoch、当前进程且 `allowed` 与 `retired:false` 同包才可应答数据。失败回复以 `denied,true` 终止，移除、重置、超时或证据失效以 `unknown,true` 终止。不得因后续迟到消息复活。协商从 ready 后首次轮询起限 30 秒。父进程仅向实际控制端投影 `capabilities.payload.directoryMapping` 四态，交接或刷新后重新核对当前会话最新证据，不能按绑定结果推断允许。不得重建根授权。
* Rust 撤销时先原子关闭供应，取消在途工作，清除未写入管道的结果，释放全部引用，随后优先发送 `directoryMappingRevoke {epoch}` 并按既有 close 流程断开。该命令匹配当前租约即停止并结束会话，无独立撤销回执，只有成功关闭才确认撤销。ready 前、写管道阻塞或故障时直接断管并按原超时回收子进程。EOF、进程退出、终态或会话关闭均应独立清理，不能依赖逐个 close 到达。普通移窗保留同一活动会话，重连须重新选择。Helper 在实际交给传输层前复查成功响应的期限、CompletionId、设备和撤销状态，已经交付的字节无法收回。

### 请求与结果

Helper 每次只发一个 `directoryMappingRequest`，Rust 回复一个 `directoryMappingResult`。下表均为 payload 的展开字段。公共字段 `epoch,requestId,op,handle` 必须原样回显。requestId 为 1 到 131072 的单调递增整数，可跳号。handle 是 Helper 在 open 时分配的正 u32（0x40000000 加当次 requestId），此后指向 Rust 保留的对象，禁止复用。它与 OS 句柄、SDK CompletionId、用户授权票据无关。所有整数用 JSON 数字，布尔用 JSON 布尔。不得附加其他字段。

| op | 请求附加字段 | status 为 ok 的结果附加字段 |
| --- | --- | --- |
| `open` | `components` 为按序相对组件数组，根为 []。`kind` 为 `any`、`directory`、`file`，`readable` 为是否有读数据或列目录权限 | `directory,size,modifiedMs` |
| `stat` | 无，文件及虚拟卷查询都先复验引用 | `directory,size,modifiedMs` 与打开快照一致 |
| `list` | `restart` 布尔，`pattern` 为星号或一个精确安全基名。首次 true 建立枚举，后续 false 沿用同一游标和匹配条件 | 一项 `name,directory,size,modifiedMs`，无更多项回 end |
| `read` | `offset,length`，非负字节偏移与精确长度，单次最多 65536，文件末尾可为 0 | `data` 为标准规范带填充 Base64，解码恰好 length 字节，零字节用空串 |
| `close` | 无 | 无，先释放引用再回 ok |

* 每个结果均必须有 `status`。失败只带公共字段和 `status`，取 `denied|notFound|changed|limit|io`，另有仅 list 的 `end`。changed 同时废弃该引用，Rust 须释放句柄。close 失败或匹配编号却操作、引用、长度、身份不一致会终止映射。旧代次、迟到或重复编号丢弃。未知、重复、非法结构按无效 IPC 处理。不要返回本地错误文本。
* directory 是布尔。size 为字节数，目录为 0，单文件和会话累计成功读出各最多 4 GiB。modifiedMs 是 UTC Unix 毫秒，范围 0 到 253402300799999。Rust 必须在会话锁和 IPC 读泵外处理，每次独立验证授权、父子链、对象类型、身份和变化，读取前后及发包前再次复核。禁止按展示名重新打开不明对象。目录遍历和匹配只在已持有的目录句柄下进行。只支持普通文件和目录，拒绝链接、重解析点、特殊对象、别名逃逸、用户未授权的挂载边界和不安全名称。Helper 仅接受无歧义 UTF-16，路径至多 2048 个码元、32 级、拆分后至多 4096 UTF-8 字节，单组件沿用 safeClipName 的 200 字节限制，并排除设备命名空间和额外快捷方式。Rust 仍须逐项独立拒绝。
* 同时最多 128 个打开引用、65536 个返回目录项、131072 个排队 IRP。设备队列最多 16 个，每个请求自入队起 10 秒，包括等待实际发送。最多 32 个等待发出的拒绝响应，私有映射 JSON 上限 96 KiB。Rust 应保留超时余量，过期或撤销必须放弃在途结果。Helper 不自动重试。超限或无法证明时拒绝操作，队列或时序失效时终止映射。
* v1 仅允许 FILE_OPEN、零 AllocationSize 和受限读访问，拒绝写入、创建、截断、删除、改名、设置属性、设备控制和未知操作。卷信息为只读合成值。列目录支持类 1、2、3、12，查询文件支持 4、5、35，卷支持 1、3、4、5、7。v2 打开已有条目也严格遵循相同读权限。
* FreeRDP 3.35.0 的 devman 通过静态 provider 加载 drive 的 DeviceServiceEntry。映射只接受本次登记对象、固定名称与非空指针指向的空字符串 Path，内置 drive 无法据此注册本地路径。只有单独验证过的 AShell 交换设备才分派给原静态 drive。DeviceData 为完整 `AShellDir` 加 NUL，PreferredDosName 只有 8 字节，使用 `ASHDIR` 补零。目标机显示名、复制互操作和策略均待验。
### 受限新建普通文件（私有 v2）

默认无映射。选择时默认只读。桌面公共版本仍为 `directoryMappingVersion:1`。原有只读、文件和交接条件都成立，并且 `directoryMappingWrite:true` 与 `directoryMappingWriteScope:"createFiles"` 同时精确出现，才可选择 `readWrite`。旧版、Web、Server 或未知范围不提供写入。原生窗口展示真实目标和路径，追加默认拒绝的第二次确认，票据只绑定该次选择。**远端可在本机创建真实文件并消耗空间，断开不会撤回已创建的文件。请勿对不可信主机或敏感目录开放。** 仅主控看到原有 ownership 模式和设备四态，绑定成功不能替代远端设备许可。

* 只有确认该模式才在 connect 发送 `directoryMapping:{"version":2,"epoch":7,"mode":"readWrite","remoteName":"AShellDir","writeScope":"createFiles"}`。ready 必须完全相等。v2 的 State、Request、Result、Revoke **每个** payload 都增加 `writeScope:"createFiles"`，包括读操作、失败和退役。任何请求还必须带 `expiresMs`（本机 Unix 毫秒，原 IRP 的绝对截止时间，仅请求带）。Rust 将剩余时间转为单调时限，预留至少一秒，最多工作八秒。v1 禁止以上附加字段。
* 请求与结果沿用上表公共字段。create 与 open 一样使用新 handle，写引用与读引用不能互换。下表操作的成功结果无额外字段。仅对活跃写引用允许 stat 返回暂存的 `directory:false,size:<已写字节>,modifiedMs:0`。不允许读回暂存数据。v2 报合成卷容量，不泄露本地磁盘信息。

| op | 请求附加字段 | 操作 |
| --- | --- | --- |
| `create` | 非空 `components`，`allocation` 为 CREATE AllocationSize | 只接受 FILE_CREATE。父目录必须已存在，目标须空缺，创建暂存。非零长度只约束最终大小，不分配、不补零 |
| `expect` | `size` | 仅对新文件接受 Allocation 或 EndOfFile 信息类的八字节长度约束，不能缩短已写数据或改变已知长度 |
| `write` | `offset,data` | 从 0 连续写入，标准规范带填充 Base64，每次 1 至 65536 字节，完整写完才回复长度 |
| `finish` | `size` | 仅由正常 CLOSE 发起。双方核对累计长度与全部长度约束，Rust 同步并复核身份、授权与期限后原子无覆盖发布。只有发布确认才允许 CLOSE 成功 |
| `abort` | 无 | 释放暂存。原 IRP 仍返回失败。无效操作、短包、乱序和长度不符不能留下可提交的引用 |

* 无声明长度时，协议只能证明连续收到的字节和正常 CLOSE，无法推断远端源文件预期长度。未写且没有正长度约束可正常创建空文件。仅支持逐块连续复制。拒绝其他创建处置、要求覆盖或截断、目录创建、改名、删除、设置属性及控制码。写路径还拒绝点开头的组件和 desktop.ini、autorun.inf、thumbs.db。依赖这些操作的复制工具可能失败。
* `conflict` 仅用于 create 或 finish，对应 STATUS_OBJECT_NAME_COLLISION，原件保留，不自动改名。`unconfirmed` 仅用于 finish，表示可能已发布但未获可靠确认，按失败回复，先检查本机文件，绝不删除或重试。撤销和超时阻止尚未获准提交的操作，已经进入系统发布调用的结果可能无法送达，不能回滚。任何写引用错误均消费引用。
* 每会话最多两个待关闭文件。复用本机文件限额配置，另按映射会话累计计费，最高每文件 256 MiB、每会话 1 GiB、512 次成功暂存，失败写入也计入字节预算。暂存无数据进展 60 秒或总计 15 分钟即释放。撤销、退役、断管均回收。Windows 限本机 NTFS 独占暂存和不替换句柄改名，Linux 需受支持的本机文件系统、O_TMPFILE 与 linkat，macOS 需私有暂存同卷且可安全克隆的本机 APFS。缺少条件直接拒绝，绝不改用交换区。
* 隔离用例见 `mapping_test.go`、`mapping_write_test.go`、`native_test.go`、`testdata/mapping_test.c`。C 用例已包含两个生产 C 文件，集中验收时仅编译该用例并链接同版 FreeRDP client、core 和 WinPR，开启断言。保留 drive_status、drive_ready 和文件剪贴板回归。

## FIL-03 文件剪贴板私有协议 v1

本节仅约定受信桌面 Rust 父进程和单会话 Helper 的 kind 1 管道。[Go](./file_clipboard.go) 与 [C](./file_clipboard.c) 已实现私有协议。Rust、前端与 Windows 系统剪贴板本批接入中，Unix 桌面适配待做。全部运行待统一验收，历史回环记录不覆盖本协议。不得据此启用 Web、预览、旧 relay 或把私有消息原样转给 WS、JS、日志。Helper 不打开本机选择、不调用系统剪贴板，不使用 RDPDR 或交换区。

### 握手与证据

* 全关沿用 `connect.payload.fileClipboard:false`，省略全部新增字段，旧 `ready` 和六字段 `capabilities` 不变。旧式单独 true 在连接前返回 `RDP_FILE_CLIPBOARD_UNAVAILABLE`。任一方向确有授权才传 true，另须同时传数值 `fileClipboardVersion:1`、布尔 `fileClipboardToRemote` 和 `fileClipboardFromRemote`，至少一个为 true。字段不全、重复、类型或总开关不符按无效 IPC 处理。旧 Helper 拒绝新字段，不降级重试。
* 仅上述 v1 在 `ready.payload` 原样回显版本号和两个方向布尔。Rust 必须逐项校验，回显只确认私有协议和本次配置。文本与文件分别使用 FreeRDP 3.35.0 的 `ClipboardFeatureMask` 位 0x01/0x10 和 0x02/0x20。即使同一 CLIPRDR 通道也不互相授权。
* 独立事件 `fileClipboardState {epoch,revision,fileClipboardToRemote,fileClipboardFromRemote,offerTransportReady}`。两个方向各取 `unknown|negotiating|denied|allowed`。无授权、缺少证据、断开、协商等待超过 10 秒为 unknown，等待通道初始化或握手时为 negotiating。服务端 general 能力不支持 v2 长名称加流式文件传输时禁用，匹配的失败回复将相应方向置 denied。每 50 ms 最多一份变化快照。未接通时 revision 可以为 0，不能发起操作。
* 入向仅在实际协商后收到当前对端格式列表，且其中唯一的 FileGroupDescriptorW 和 FileContents 分别使用不同的注册格式 ID，才为 allowed。此时尚未请求清单或内容。出向要求实际协商文件流和初始空列表的匹配成功回复，才有私有布尔 `offerTransportReady:true`。这只表示可以尝试一次明确确认的提供。出向在实际文件格式列表得到匹配成功回复前仍为 unknown。文本确认、空列表成功、入向能力、共享开关都不能单独产生出向 allowed。
* SDK 的 `channels/cliprdr/client/cliprdr_main.c` 没有逐方向组策略预授权信号。[首次出向契约](../../docs/rdp-desktop-files.md#首次出向与四态)只允许当前受信任的直接控制桌面窗在本地已明确授权出向、v1 方向协商通过、租约有效、revision 为正且无拒绝或失效时主动尝试。Rust 仅在最新同租约 `fileClipboardState` 中 `fileClipboardToRemote === "unknown"` 且 `offerTransportReady === true` 时，才可在当前主控同一 WS `capabilities.payload` 发 `fileClipboardToRemote:"unknown"` 和 `fileClipboardCanAttemptToRemote:true`。不透传私有字段，不伪造 allowed。
* 提示无授权意义，其他状态配 false，旧端缺省 false。无关更新保留原值，任一出向字段更新都须同包严格判定。孤立 true、错类型、拒绝、协商中、旧代次和预览均不能尝试。原出向 allowed 路径保留，入向必须显式 allowed。刷新、重连和交接清除尝试资格，等待新证据。
* 仅用户点击 prepare 才读取本机清单，复核并二次确认 commit 才公布 FileGroupDescriptorW 和 FileContents，不自动探测。每次均须本次格式列表匹配的成功 ACK 才可向对端提供文件名或内容、发 `fileClipboardOffered`。拒绝即停供，不重试。offered 只表示本次已供粘贴，不证明通用策略或粘贴结果。Rust 和前端须容忍 WS 与 Tauri 回执乱序，unknown 加可尝试转 allowed 时保留当前有效提交。权限丧失立即失效，迟到回执不得恢复提供。
* Rust 在私有通道外校验真实窗口、sid、controlToken、viewId、generation、当前 socket、方向授权与用户动作，维护同一控制端的引用。授权撤销沿用断开语义。刷新、交接或控制端失效先在 Rust 作废旧引用，递增独立正 u32 租约并发 `fileClipboardReset {epoch}`。初值 1，禁止回绕，和帧 epoch 无关。仅接受更大值，重置不重放旧许可信号。入向须等新的远端文件格式列表，出向须等新握手，服务端不再握手时需重新连接。切到文件管理器只失焦时不要 reset。旧代次回复、异步读出、已写入管道的包都须在 Rust 再次丢弃。

### 命令与事件

下表字段均在 `payload`，每行均另带 `epoch,offerId`。offerId 由 Rust 为每次 prepare 生成独立随机 32 位小写 hex，本进程不复用。revision 是最新状态中的正 u32 剪贴板版本，direction 只取 `toRemote` 或 `fromRemote`。items 为有序 `[{name,size}]`，仅安全普通文件基名和字节长度。每条私有消息必须使用精确字段。

| type | 方向 | 附加字段和时点 |
| --- | --- | --- |
| fileClipboardPrepare | Rust → Helper | `revision,direction`，仅 toRemote 必须再带 `items`。明确点击后才从本机读取选择或向远端索取描述符 |
| fileClipboardPrepared | Helper → Rust | `revision,direction,items`。Rust 复核来源、顺序、身份、长度，计算 count、bytesTotal、names，向用户复核。没有有效选择时由 Rust 返回 null |
| fileClipboardCommit | Rust → Helper | `revision,direction`。再次确认后才可发布本机文件格式或允许读远端内容 |
| fileClipboardOffered | Helper → Rust | `direction:"toRemote"`。匹配的文件格式 ACK 成功才可映射到 offered |
| fileClipboardReadable | Helper → Rust | `direction:"fromRemote"`。允许延迟读取。仅 Rust 在本机剪贴板设置成功并复核所有权后才能给出 clipboardReady |
| fileClipboardRead | 读方 → 源方 | `requestId,index,offset,length`。toRemote 由 Helper 向 Rust 请求，fromRemote 由 Rust 向 Helper 请求 |
| fileClipboardData | 源方 → 读方 | 精确回显上行四项，另带 `data`，标准带填充 Base64，解码后恰为 length 字节。空文件使用空串 |
| fileClipboardCancel | Rust → Helper | 无。按引用幂等停止，源改变、读取失败或用户取消均须及时收回。Rust 自行保留本地已知的终止原因 |
| fileClipboardEnded | Helper → Rust | `reason` 取 changed、canceled、expired、failed。仅匹配当前租约和引用时向所属控制窗发去掉 epoch 的同名 WS 事件 |

* 单会话一个引用，单请求在途。requestId 为每次提供内严格递增的正 u32，index 从 0 开始，offset 和 length 为非负 u32。Rust 每次读写前后独立复核授权、持有的普通文件句柄、变动和系统剪贴板版本，主动变化时取消旧引用，避免将自己写入的剪贴板循环再提供。只撤销仍由自己持有的内容。任何回执缺失先检查，不自动重试，不推断落盘。
* 入向每项第一次读取先发 SIZE 校验 8 字节小端长度，再按需 RANGE。仅空文件允许 offset 和 length 都为 0，也须发一次 Read。出向 SIZE 来自确认清单，RANGE 请求遇 EOF 截短，位置超出文件拒绝。协商支持锁时入向在请求描述符前加锁，释放时解锁。出向接受一个有效对端锁，拒绝旧锁、错误 ID 与冲突请求。无锁仅限当前格式版本，无法保证对端未通告的同长度源文件修改。剪贴板变化立即停供，不通过发布空列表覆盖新内容。
* 文本与清单共用一个无编号响应槽。取消后先丢弃旧响应，再发新请求。文件格式列表等待先前 ACK 排空，流 ID 单调不复用。匿名响应依赖 CLIPRDR 有序且每请求一次响应，迟迟不回时保持隔离，无法从协议中识别伪造重复回复。SDK 过滤掉整个列表时通过其自动 ACK 观察所有者变化。SDK 回调前的解析、分配和畸形 PDU 导致的断开不受本层控制。
* 上限为 64 项、每名 200 UTF-8 字节、每项 256 MiB、总计 1 GiB。禁止目录、链接及特殊属性、路径、设备名、大小写折叠重名和非规范描述符。每块 64 KiB，每引用最多 65,536 次请求和 2 GiB 计费流量。每会话最多 4,096 个引用，每通道最多记录 4,096 个对端锁 ID。清单、发布或单次读等待 10 秒，复核 60 秒，提交起有效 5 分钟。匿名槽等待超时不会被后续请求抢用。
* 文件命令 payload 至多 96 KiB，外层仍限 1 MiB。文件输入、输出各 8 项，SDK 仅一个待取槽，不等待 Rust 或文件 IO。写管道优先既有控制与帧，已开始写的单包不可抢占。拥堵时停止该提供，保留当前结束通知，输入溢出禁用该租约的文件操作，不占原控制队列。Rust 同样需要限流、独立超时和失效清理。
* 隔离用例在 `file_clipboard_test.go`、`native_test.go` 与 `testdata/file_clipboard_test.c`。后者已包含生产 C 文件，集中验收时单独链接同版本 FreeRDP 和 WinPR，开启断言，不加载桌面剪贴板或发起登录。


## 私有光标状态（版本 1）

仅新版 Rust 在清空环境后为子进程设置 `ASHELL_RDP_CURSOR=1`。新版 Helper 据此在私有 `ready.payload` 中返回 `cursor: 1`，并启用 kind 1 的 `cursor` 事件。任意一端为旧版时沿用原通道，无新增 connect 字段、命令、帧类型或 ACK。Rust 不向 HTTP 能力、WebSocket 或渲染层宣告支持。

* 回调在软件 GDI 初始化后接入 FreeRDP 3.35.0 的 PointerNew、PointerLarge、PointerColor、PointerCached、PointerSystem、PointerPosition。每会话 128 槽，单边 1–96，RGBA 存储最多 4.5 MiB。按 16 位对齐逐行校验 XOR 和 AND 长度，支持 1/8/16/24/32 bpp，8 位需要有效调色板，仅 32 位可省略 AND。反色沿用 SDK 近似结果。无效替换清除对应槽，缓存缺失、尺寸、热点、位置、掩码或转换异常回退默认。SDK 在回调前自行拒绝的包或已修正的热点，应用层无法再处理原值。
* `payload` 包含桌面 `epoch`、`position`（远端热点坐标 `{x,y}` 或未知时为 null）。新代次和形状变化时携带 `shape`，仅位置变化时沿用同代次上次形状。`shape.kind` 为 `default`、`hidden` 或 `rgba`。最后一种另有 `width,height,hotX,hotY,pixels`，像素为标准 Base64 的逐行紧排 RGBA8，从上到下，解码后恰为宽 × 高 × 4 字节。热点必须落在形状内部。
* 协议线程先处理输入和画面，光标最多每 20 ms 发布一次。输出队列有积压时只保留最新状态，空闲后补发，无需等画面 ACK。桌面像素、共享内存和帧序号独立。刷新、恢复、共享映射切换后重发完整光标，尺寸变化另清位置。Rust 在重建期间清空旧状态，丢弃错代更新，当前代次内容异常回退默认。
* 后续消费者按当前套接字、控制代次和桌面代次读取 `Session::cursor_snapshot(key, generation, epoch)`。首个完整画面确认后仅当前控制端可读，交接后新控制端重新取快照。返回 None 就移除叠层。位置只代表最近一次服务端提示，不能当作持续输入或移动本机系统指针。绘制时用桌面像素坐标减热点，按画面边界裁剪并套用一次视图变换，不能改变点击坐标。静止画面也需响应光标变化。后续接入 Web 时须先单独协商消费者支持。

独立 SDK 回调测试可在本目录用 `cc testdata/cursor_test.c cursor.c $(pkg-config --cflags --libs freerdp-client3 freerdp3 winpr3) -o cursor-test` 编译，在 Windows UCRT64 另加 `-D__STDC_NO_THREADS__=1`。测试不发起登录。

## 会话能力

HTTP `GET /api/rdp/capabilities` 描述本地运行环境。每次登录后，Helper 在 `ready` 之后、首帧之前发送一次完整的 `capabilities`，随后在协议循环观察到变化时重发整份快照。通道回调只更新内存，不从回调写管道。无需为能力事件发送 ACK。

| 字段 | 状态字段 | 允许条件 |
| --- | --- | --- |
| `fileTransfer` | `fileTransferState` | 公开通道回调观察到唯一 AShell 文件系统设备的声明，随后收到同一 RDPDR 通道、相同设备 ID 的完整 `PAKID_CORE_DEVICE_REPLY`，结果为零 |
| `textClipboard` | `textClipboardState` | 已授权至少一个方向，收到 CLIPRDR MonitorReady 且成功回复能力与格式列表。每次读写仍受方向限制 |
| `dynamicResolution` | `dynamicResolutionState` | 收到 DISP DisplayControlCaps，具有可用的监视器数、面积及布局发送接口。实际尺寸仍以 `ready` 或 `resize` 为准 |

`allowed` 对应 true，`denied` 对应 false。对于文件和文本，`unknown` 和 `negotiating` 均对应 null。分辨率字段始终为布尔值，只有 `allowed` 为 true。未观察到协商时为 `unknown`，等待设备答复或频道初始化时为 `negotiating`。超时、未加入、仅加入频道、单次复制失败都不产生拒绝结论。当前可确认的拒绝是匹配设备的非零应答。CLIPRDR 就绪不保证某次粘贴成功，也不代表有文件剪贴板权限。

Rust 合并旧版 Helper 的部分更新，缺项沿用原值，初始未知。旧版无会话消息时不推断远端策略。预览、切换控制代次和恢复时按目标视图授权重新生成快照。禁用的方向不会因能力上报而开启。明确拒绝驱动器后禁止新建上传和启动排队中的上传，已在交换区的文件仍能列出、取回或取消任务。已开始的流仍归会话所有。文本拒绝时禁止剪贴板收发，仍可使用普通键盘输入和撤销共享。

## Windows 原生帧

仅在本地内嵌视图取得原生绘图权后，父进程按当前桌面尺寸分配一个匿名映射，最多 64 MiB。父进程只读映射，将不可继承的写映射句柄复制进当前子进程。没有共享对象名、请求指定的 PID 或文件路径。旧 helper 未声明能力时使用画布。以下消息仅供私有管道使用。

* `sharedBind {id,handle,width,height,epoch}` 切到新映射并刷新。子进程映射后立即关闭收到的句柄。句柄消费后发送 `sharedBound {id}`，此消息不表示画面已呈现。父进程同时最多允许一个在途句柄。映射失败上报 `sharedFailed {id}`，恢复兼容帧。
* `sharedFrame {id,slot,epoch,seq,base,full,bytes,crc32,parts,copyMicros}` 只描述完整批次。沿用单帧背压，槽号固定为 0。全量为一个矩形，增量按行优先的 128 像素网格裁剪。每项为 `[x,y,width,height,offset,stride]`。像素按 RGBA8 紧密排列，偏移和行跨度以字节计。CRC32 IEEE 覆盖实际写入的字节，用于发现复制错误。
* Rust 复制至自有内存并校验后发 `sharedRelease {id,slot,epoch,seq}`。只有匹配当前租用批次才能释放。GPU 完成后才发普通 `ack {seq}`。等待期间合并变化。刷新可撤销待呈现帧，仍须等待读者释放槽。
* `sharedRefresh {id,epoch}` 在同一映射上请求新代次全量。绑定与刷新都须匹配刷新后的画面代次，防止尺寸变化后误用迟到的命令。`sharedStop {id}` 解除映射并暂停，`refresh {}` 解除映射并切回画布全量。尺寸改变时直接解除旧映射。更换映射不会影响父进程尚未完成的私有复制。

## Linux 和 macOS 桌面共享帧预接线

仅适用于 x86_64 和 ARM64 的桌面父进程及对应的 cgo helper。此阶段没有 GTK 或 NSView 宿主，用户仍使用画布，公开能力不包含 `native-wgpu` 或 `nativeWindow`。

* 在父进程显式设置 `ASHELL_RDP_UNIX_SHARED=1` 且未设 `ASHELL_RDP_NATIVE=0` 时，每次启动建立一对私有非阻塞 Unix 数据报套接字。仅本次子进程继承其中一端。私有环境项 `ASHELL_RDP_SHARED_SOCKET` 携带版本、套接字编号和一次性随机值。helper 核对类型和问候报文后设置关闭继承标记，才在 `ready` 中返回 `unixSharedFrames: 1`。此协商不进入 WebSocket、请求参数或 `connect`。任一端缺少支持时不发送共享命令。无头服务不创建该通道。
* 后续平台宿主须先验证窗口归属、可见布局与控制权，再调用 `Session::bind_unix_frames(socket_key, generation)`。只有此时才申请一个按实际像素数计的槽，最多 64 MiB。一次最多一个在途描述符。每次新绑定使用递增的会话内 ID 和新对象。父进程用 `SCM_RIGHTS` 传递单个描述符，随附 20 字节小端 `id:u64, epoch:u32, width:u32, height:u32`。对应管道命令 `sharedBind {id,epoch,width,height}` 禁止携带句柄、fd 或路径。接收方核对报文、对象类型、属主和容量。
* Linux 要求内核支持 `memfd_create` 和长度封印。helper 在自有缓冲区整理 RGBA 后用 `pwrite` 写入，父进程按偏移读取。macOS 要求 POSIX 共享内存、描述符传递、`PROC_PIDFDPSHMINFO` 校验与当前进程 Mach VM 复制。随机名以 0600 排他创建并立即解除，名称不传递。映射地址只交给系统复制调用。两端都不把共享区直接用作语言层切片。受限沙盒、系统调用失败、短写、空间不足或校验失败时回退画布。共享槽以外还需为 helper 暂存和父进程的独立快照预留内存。
* 复用上述 `sharedBound`、`sharedFrame`、`sharedRelease`、`sharedRefresh`、`sharedStop`、`sharedFailed` 与全会话帧序号。Rust 校验代次、基准、矩形、长度和 CRC32 后释放槽。消费者用 `next().await` 取有独立所有权的 `Frame.parts`，仅在当前画面 GPU 完成后调用 `complete(&frame)` 发送 ACK。消费对象在会话锁外持有和释放。刷新作废旧回执，尺寸变化、交接、退出或消费端关闭会回收绑定。平台宿主需在窗口失效时丢弃消费对象，布局恢复后重新绑定。

集中验收待各目标实机执行。Rust 启动子进程时清空继承环境，单独编译 Go 测试程序可能找不到 FreeRDP。按 [GFX-01 Unix 共享帧验收](../../scripts/rdp-acceptance/README.md#gfx-01-unix-共享帧验收) 用当前源码和专用 FreeRDP 3.35.0 SDK 生成带私有运行库的测试进程。将输出的绝对路径设为 `ASHELL_RDP_TEST_PEER`，在同批源码上启用 Rust `desktop`，离线精确运行被忽略的 `rdp_unix_shared_cross_process`，确认恰好运行并通过一个用例。不要给子进程注入加载器路径。子进程只生成带行填充的本地图案，使用产品管道、描述符收发和帧处理，无需远端或窗口。GTK、NSView 图形宿主尚未接入，普通 Rust、Go 用例和 Windows 兼容回归另验。

## 离线验证与缺口

缺少 C 工具链时在 POSIX shell 用 `CGO_ENABLED=0 go test -count=1 -cover ./...` 和 `CGO_ENABLED=0 go vet ./...`，在 PowerShell 先执行 `$env:CGO_ENABLED = "0"` 再执行相应 Go 命令。覆盖管道格式、输入校验、取消、证书决定、交换目录、中文剪贴板、图块回读、ACK、重建和释放按键。禁用 cgo 时不会生成可用的连接程序。启用 cgo 后另有 `TestNativeSetupBeforeConnect`，验证真实 FreeRDP 上下文及设置的创建和释放，在连接前取消。

[Windows x64 回环](../../docs/rdp-loopback.md) 使用专用 SDK 和一次性身份，覆盖 NLA 登录、证书确认和指纹变化、首屏、输入、CLIPRDR、RDPDR 和进程回收。正式包原生 SSPI、实际许可证交换、动态分辨率和真实目标策略还需独立验证。远端光标图像及文件剪贴板尚未实现。

跨进程测试需要 Windows 硬件 DX12。使用 `go test -c -o <独立路径>/rdp-peer.test.exe .` 编译测试进程，将 `ASHELL_RDP_TEST_PEER` 设置为该文件的绝对路径，再在 src-tauri 中执行 `cargo test --offline --locked --lib rdp_shared_cross -- --include-ignored --nocapture`。测试仅使用带行填充的本地 RGBX 测试图，不发起 RDP 连接。
