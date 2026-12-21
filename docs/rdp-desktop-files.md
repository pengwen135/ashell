# 桌面文件交付与实施对照

对应[规格](./FreeRDP-wgpu.spec.md) OPS-01、FIL-01/03/05。实现与[限定影响回归](./rdp-acceptance.md#2026-12-21-限定影响回归)分列。以下平台条件按源码说明，真实用户桌面操作均待验。

| 路径 | 当前实现 | 交付条件 |
| --- | --- | --- |
| 桌面原生上传 | [上传适配器](../src/utils/rdpNativeUpload.ts)与 [Rust 上传命令](../src-tauri/src/service/rdp/upload.rs)已整合 | 同版 Tauri 控制窗、交换区授权、确认来源及匹配的新任务 |
| 交换区取回与原生另存 | [RdpFiles](../src/components/RdpFiles.vue) → [保存适配器](../src/utils/rdpNativeSave.ts) → [Rust 保存命令](../src-tauri/src/service/rdp/save.rs) 已整合 | 同版桌面包、已授权交换区、来源就绪、目标文件系统可安全发布 |
| 文件剪贴板 v1 | [前端](../src/utils/rdpFileClipboard.ts)、[Rust 桌面命令](../src-tauri/src/service/rdp/file_clipboard/desktop.rs)及 Go/C Helper 已接线，真实平台均待验 | Windows、macOS Finder 和本机 X11 有条件双向。按方向授权、协商并逐次确认 |
| 额外目录映射 | [前端](../src/utils/rdpDirectoryMapping.ts)、[Rust 命令](../src-tauri/src/service/rdp/mapping/desktop.rs)与 [Go/C Helper](../crates/ashell-rdp/mapping_protocol.go) 已接线，三平台待验 | 默认关闭，v1 只读或 v2 受限新建，须原生授权、绑定会话及独立 RDPDR 许可 |

FIL-03 按 [Helper 私有协议](../crates/ashell-rdp/README.md#fil-03-文件剪贴板私有协议-v1)配套交付。旧 Helper 拒绝新字段，不降级重试。未配套时保持关闭，不宣告平台支持。额外目录映射使用独立 RDPDR 设备，用户目录不进入交换区 `drivePath`。

## 验证边界

本轮 `qa-d2092301/front/node-test.log` 覆盖前端授权、任务回执、交接和失效处理。浏览器 PUT、GET、ZIP 与隐藏 Tauri 渲染不能证明原生文件操作成功。沿用 `qa-d11ad797/rust/desktop-rdp.log` 的 Windows x64 单测，按模块定位如下。

- `upload::tests` 覆盖拖入事件匹配、确认后扫描、来源变更、任务认领、取消及重试。未实操系统选择器或拖放。
- `save::tests` 覆盖空文件、普通文件和 ZIP 发布、并发同名拒绝、提交前取消与回执丢失。未实操另存对话框。
- `file_clipboard::` 覆盖方向、确认、撤权、Windows 格式与私有暂存。未读写用户剪贴板或验证真实粘贴。
- `mapping::` 覆盖只读拒写、二次确认、禁止降级、空文件与分块新建、父目录替换、同名抢占、额度、撤权及清理。前批 `helper/go-test.log` 的 `TestMapping*`、`TestCreateFiles*` 及 `helper/{mapping,file_clipboard}.json` 的 C 程序退出记录补充协议证据。真实文件管理器互操作仍待验。

## 交付开关与权限来源

同一冻结清单配套构建前端、Tauri/Rust、Go Helper 和专用 SDK 运行库，记录平台、架构、各产物摘要及策略。仅在整条路径实现且获准时按平台公布能力。混版、缺件、权限或安全保证不足时关闭对应入口，后端也须拒绝越权请求。回退先结束相关会话、核对清理，再整套回到匹配版本，重新授权。Web 沿用文件面板。

现有进程开关 `ASHELL_RDP_ENABLED=0` 关 RDP，`ASHELL_RDP_FILES_ENABLED=0` 关闭交换区文件能力、额外目录映射及桌面文件剪贴板，`ASHELL_RDP_DIRECTORY_DOWNLOAD=0` 关目录 ZIP 取回，`ASHELL_RDP_NATIVE=0` 仅关原生渲染。文件剪贴板与映射均须逐次授权。不得绕过系统或远端策略。`clipboardDirections` 只管文本，`directoryDownload` 只管快照。

[HTTP](../src/api/rdp.ts) 以下相对 `/api/rdp`。`GET /capabilities` 给出本机支持上限。`POST /sessions` 发送 `{hostId,width,height,password?,sharing}`，返回 `{sid,controlToken,ticket}`。受控 HTTP 使用 `X-RDP-Control`。[控制窗](../src/components/RdpView.vue)只处理当前会话、当前代次及有效连接的事件。预览、旧 relay、已交出控制权的窗口均不得发起桌面文件操作。

WS `ownership.payload` 表示本次控制权携带的授权。`capabilities.payload` 表示远端协商结果。下文“四态”指 `negotiating`、`allowed`、`denied`、`unknown`，与 [fileTransferState](../src/utils/rdpChannels.ts) 同义，旧 `fileTransfer` 布尔或空值不能代替四态。只有 `allowed` 表示远端允许。FIL-03 首次出向另有主动尝试提示，四态不变。刷新、恢复、交接后清除旧许可，重等新信号。缺失或非法值不能授予权限。

原生命令参数均为顶层 camelCase。下列精确回执拒绝多字段、错类型、错引用和错模式。`saveId`、`offerId`、`mappingId` 各为 32 位小写十六进制，按用途隔离，不作路径或跨会话凭据。**回收只限本会话自有暂存、租约、交换区及引用**。本地原件、映射目录及其内容、同名既有文件、已发布目标都不进入清理范围。

### 断开前文件保护

[控制窗](../src/components/RdpView.vue)在主动断开、重连、[关闭标签](../src/composables/useTabs.ts)和撤销共享前按当前风险提示。已绑定映射时提醒撤销、取消传输和清空交换区。开启交换区或已移窗时提醒先取回文件，[文件面板](../src/components/RdpFiles.vue)仍在选择、扫描、排队或传输时另提示任务将取消。取消断开可返回保存，确认丢弃才继续。

即使没开交换区，只要当前文件剪贴板控制窗正在准备或仍持有提供引用，就合并提示先完成粘贴并核对文件，或放弃本次操作。确认框返回后复核控制对象、连接及代次，防止旧确认作用到新会话。受控窗口有交换区、映射或上述剪贴板风险时也通过 `beforeunload` 请求离开提示，是否显示由宿主决定。意外断线不依赖弹框，恢复期交换区保留及会话销毁清理另验。

## FIL-01/05 桌面原生上传

当前控制窗须在线、可见、未遮挡，打开文件面板，已授权 `drive` 且远端未明确拒绝。协商中可准备交换区文件，不能据此认定远端已可访问。Rust 校验会话、控制令牌、真实窗口、视图归属、连接、控制代次及上传授权修订号。会话未启动、无画面尺寸、证书待确认、预览或交接中不得新领来源。Web 保留原有上传流程。

1. **选择。** `rdp_upload_choose({sid,controlToken,kind})` 中 `files` 选普通文件，`folder` 选一个目录。仅 `kind:"drop"` 必须额外带 `paths`，其余模式连 `null` 也不能传。原生选择取消返回 `null`，成功精确返回 `{selectionId,names}`，只展示根名称。`selectionId` 和下述 `sourceId` 均为 32 位小写十六进制。选择阶段只检查根，不递归、不读取文件内容。
2. **拖入与确认。** [落点路由](../src/composables/useFileDropBridge.ts)会经 JS 传递 OS 原路径。Rust 只认[同窗真实拖入事件](../src-tauri/src/service/rdp/upload/drop_event.rs)留下的单次记录，须在 5 秒内消费，逐项核对路径、顺序和当时的会话所有者。新拖入或进入事件淘汰旧记录。缺失、伪造或过期时改用选择器。拖入可打开文件面板，和选择器一样须先复核名称、明确点击确认才扫描。5 秒限制针对事件匹配，无需在 5 秒内确认。
3. **收集。** `rdp_upload_collect({sid,controlToken,selectionId})` 每次选择只可收集一次，精确返回 `{selectionId,items:[{sourceId,name,size,relativePath}]}`。[前端](../src/utils/rdpDesktopFiles.ts)核对引用唯一、根名、相对路径、大小和限额。[Rust](../src-tauri/src/service/rdp/upload/source.rs)逐级检查对象身份，拒绝链接、重解析点、多硬链接普通文件、特殊文件、快捷方式和目录内跨卷项。空文件可传，空目录含空子目录会拒绝整次扫描。按文件数、目录数、单文件和会话字节限额检查，成功后按文件串行排队。
4. **建任务并发送。** 每项先 `POST /sessions/{sid}/transfers` 发送 `{direction:"upload",name,size,relativePath}`。只接收同会话、有效且未用的 `transferId`，`direction` 和 `stage` 均为 `upload`、`status:"queued"`、`bytesDone:0`、`bytesTotal` 等于源大小，无错误和落点。创建返回明确失败时不发送。`rdp_upload_send({sid,controlToken,selectionId,sourceId,transferId,onProgress})` 只认收集后新建、路径与大小匹配的任务。同一来源不能并发认领，成功后不可重放。绝对路径、来源票据和本地文件内容不进入 HTTP 建任务请求或任务快照。
5. **写入与回执。** [本机复制](../src-tauri/src/service/rdp/files/upload.rs)认领后才打开内容，分块复核句柄，检查长度、同步暂存并复核来源后沿用交换区发布逻辑。Channel 的 `{bytesDone}` 按实际写入递增，约 100 毫秒节流。直接成功回执须是同任务同会话的上传快照，`status:"completed"`、`stage:"placed"`、`bytesDone === bytesTotal === size`、无错误且有安全相对 `placedPath`。同名时按实际落点显示。历史 GET 可识别完成但缺安全落点的旧任务，不猜复制路径。交换区完成不证明远端已复制。
6. **释放。** `rdp_upload_release({sid,selectionId})` 按原窗释放待确认、扫描或未认领来源，幂等返回 `true`，不能取消已认领任务。同批共享释放操作，最后一个排队或可重试来源移除时释放。新选择替换尚未确认或正在扫描的选择，已入队批次独立。选择、待确认和扫描各阶段期限为 300 秒。清单自建立或最近成功认领起 1800 秒过期，过期后须重选。

**移窗和撤销。** 关闭面板使未确认选择失效，已排队来源可继续。交接使旧授权失效，旧窗停轮询、释放本地引用，不再用旧令牌发请求。已认领复制归会话，可继续完成，旧窗停止接收进度。新窗通过 `GET /sessions/{sid}/transfers` 接续查看、取消，不继承读取本机来源的权限。远端明确拒绝后停止新上传，保留已认领任务和取回。主动撤销共享沿用断开清理。单任务取消走受控 `DELETE /sessions/{sid}/transfers/{transferId}`，以实际终态为准。

**错误与重试。** 原生命令缺失提示不可用。`RDP_UPLOAD_UNSAFE`、`RDP_UPLOAD_USE_FOLDER`、`RDP_FILE_CHANGED`、`RDP_ACCESS_DENIED` 分别处理不安全来源、目录选择、来源变化和权限失效。`RDP_FILE_NAME_CONFLICT` 不重投同一路径。`RDP_UPLOAD_READ` 与 `RDP_FILE_IO` 区分源读取和交换区写入，`RDP_FILE_QUOTA` 与 `RDP_TRANSFER_LIMIT` 区分限额和繁忙。`RDP_TRANSFER_TIMEOUT` 表示传输超时，`RDP_TRANSFER_INTERRUPTED` 表示中断。发送 120 秒无有效字节增长、回执不完整或通道中断时，按任务 ID 查询唯一匹配快照，未确定终态保留“检查”提示，禁止自动重发。只有可重试行且来源仍有效时，用户再次确认读取才新建任务，失败或取消前预建的任务不能复用。


## FIL-01/05 原生另存

1. 已启动的当前桌面控制窗须有 `drive` 授权，来源为[交换区](../src-tauri/src/service/rdp/files.rs)唯一匹配的 `ready` 条目。`rdp_save_choose({sid,controlToken,name,title})` 使用安全文件名和本地化标题。原生对话框取消返回 `null`，选定精确返回 `{saveId}`，绝对路径留在 Rust。Rust 等待选择和选定后未领用分别限 300 秒，运行与提交不沿用该期限。
2. 选定后才 `POST /sessions/{sid}/transfers`，发送 `{direction:"download",fileId}`。仅经确认的目录快照加 `confirmSnapshot:true`，该 POST 超时 120 秒。按[任务校验](../src/utils/rdpFiles.ts)核对同会话、新建下载任务、有效 `transferId`、下载阶段、`queued`、零进度、无错误和落点。普通文件核对源大小，ZIP 核对快照实际长度与限额。Rust 复核控制窗、选择、来源身份及任务，禁止换源和重用。
3. `rdp_save_download({sid,controlToken,saveId,transferId,bytesTotal,onProgress})` 通过 Tauri Channel 发送 `{stage:"saving"|"committing",bytesDone}`。实际写入从零开始，单调且不超总量，满量才进入提交。前端 120 秒无新增字节或进入提交等进展即提示检查。直接调用的唯一成功回执为精确 `{status:"saved",transferId,bytesDone}`，任务匹配且字节等于总量。桌面历史记录须为无错误、无落点且字节完整的 `completed` 下载，阶段为 `savedLocally` 才显示已保存。仅进度满、进入提交、普通 `completed` 或 Web 的 `sentToBrowser` 均不足以确认本机保存。
4. POST 失败释放选择。`rdp_save_cancel({sid,saveId})` 仅同窗有效，`true` 表示释放未用票或已请求取消，过期、不匹配或已提交阶段返回 `false`。交接使旧选择失效，旧窗不得再发起写入，已运行任务可能继续，不能承诺回滚提交。

发布调用、发布后复核或回执丢失可能留下完整目标。`RDP_SAVE_UNCONFIRMED` 即使没收到 `committing` 也须先检查目标，不自动重试或删除。历史失败任务同码或旧 `RDP_FILE_IO` 且 `bytesDone === bytesTotal`（含零）同样处理。`RDP_SAVE_CLEANUP` 单报清理失败。明确取消、源变化、不安全路径、拒绝和写入失败分别提示，重新保存须重新选择。

| 平台 | 固定目标父目录、拒绝链接及覆盖，不支持时停止 | 来源就绪边界 |
| --- | --- | --- |
| [Windows](../src-tauri/src/service/rdp/save/windows.rs) | 盘符绝对路径，逐级以句柄排除重解析点，排他暂存，以目录句柄相对重命名且禁止替换 | 普通文件须通过可读检查 |
| [Linux](../src-tauri/src/service/rdp/save/unix.rs) | 目标目录 `O_TMPFILE` 匿名写入，经 `/proc/self/fd` 与 `linkat` 无覆盖发布 | 普通文件还需匹配 `IN_CLOSE_WRITE` 关闭戳 |
| [macOS](../src-tauri/src/service/rdp/save/macos.rs) | 私有租约与目标须同卷、本机 APFS、支持克隆，目标不能在租约内。预检无覆盖和目录同步，匿名暂存后 `fclonefileat`，复核属主、0600、设备、独立 inode、单链接、长度并同步目录 | 普通文件需下述 `driveClose` 关闭证明，不能只看可读或大小稳定 |

### macOS 普通文件就绪 · 已接线待验

- macOS x64、ARM64 的 [Go/cgo Helper](../crates/ashell-rdp/native.go)在启用交换区、继承私有 Unix socket 并成功安装 RDPDR 观察器后，才在 Helper 的 `ready` 消息带数值 `driveClose:1`。这只协商通道。`ASHELL_RDP_DRIVE_CLOSE` 由父进程为该子进程传递描述符与校验信息，不是用户开关。旧 Helper、缺通道或版本不符时普通文件保持未就绪，macOS 不采信旧 `fileReady`。
- [Darwin 检查](../crates/ashell-rdp/drive_ready_darwin.go)要求下载区位于启用属主检查的本地 APFS。只认“下载”根下的直接普通文件，同设备、当前有效用户所有、单链接。[观察器](../crates/ashell-rdp/drive_ready.go)关联 CREATE、WRITE、SET_INFORMATION 和 CLOSE 请求与完成，独立只读句柄固定对象，核对 Helper 内唯一 WinPR 写描述符在关闭后消失。须写入覆盖完整、无挂起操作、长度和元数据一致、CLOSE 成功。零字节也须有明确创建或截断依据。仅预分配、存在空洞、并发写或改名不能证明就绪。
- [Rust](../src-tauri/src/service/rdp/files/drive_ready.rs)按序读取私有通道的重置、失效和关闭记录，按设备、inode、长度、修改及状态变化时间和文件名摘要匹配。最多保留 64 个有效证明，观察器单文件上限 256 MiB，仍受会话限额约束。列表、建任务、下载和另存都复核证明。重开写入使旧证明失效，证明变化时列表换发 `fileId`。断流、残帧、跳号、重放或异常积压会清除证明并关闭该通道。
- **实机待验。** 两种架构分别用同版 FreeRDP/WinPR 3.35.0 专用 SDK 与真实 RDPDR 交换区核对分片请求、完成顺序、实际写描述符生命周期和关闭前后列表。覆盖空文件、分块写、重开覆盖、同名替换、断流、旧 Helper 及旧任务拒绝。另验 APFS 目标发布。[跨进程用例](../src-tauri/src/service/rdp/tests/drive_ready.rs)配合 [Go 测试 peer](../crates/ashell-rdp/drive_ready_darwin_test.go)使用真实描述符和合成 IRP，不能证明 SDK 实际调用顺序。

目录取回另需树未忙及用户确认当前快照。快照成功不保证远端已结束复制。

## FIL-03 文件剪贴板 v1

仅受信 Tauri desktop 且 `capabilities.fileClipboardVersion === 1`（数值）。`fileClipboardToRemote`、`fileClipboardFromRemote` 分别严格为 `true` 才提供对应方向。登录各自默认关，逐向明确勾选，与 `textClipboard`、`drive` 独立。 [Rust 方向判断](../src-tauri/src/service/rdp/file_clipboard.rs)要求桌面适配已注册且文件功能开启。[能力接口](../src-tauri/src/service/rdp/mod.rs)在 Helper 检查成功且至少有一个方向可用时才公布版本及两个布尔值。单向时，登录和会话面板只为可用方向显示控件，另一方向提示不可用。仅在 `fileTransfer === true` 时附交换区提示，仍须另行授权。

- [sharing 请求](../src/utils/rdp.ts)中 `fileClipboard` 等于两个方向的逻辑或。任一获授权才传 `fileClipboard:true` 和成对布尔 `fileClipboardToRemote`、`fileClipboardFromRemote`。全关、Web 或旧端仅保留 `fileClipboard:false`，不增加文件方向字段。
- `PUT /sessions/{sid}/sharing` 发送完整共享选择，保留未撤销方向和其他授权。撤销任一在用授权前警告断开、清空交换区，先取回文件。沿用断开清理语义。确认须 `disconnected:true`、`requiresReconnect:true`、`drive:false`、`textClipboard:false`、`fileClipboard:false`，文件方向均 false 或成对省略，文本方向均 false 或仅在无文本方向能力时成对省略，`reason` 为空或 `RDP_RECONNECT_REQUIRED`。残缺、迟到、跨代回执不得确认撤销，结果不明保留主动断开。
- `ownership.payload` 沿用 sharing 的文件总开关和方向布尔。独立窗只接收总开且成对有效的明确授权，主窗再与原始意愿取交集。`capabilities.payload.fileClipboardToRemote`、`capabilities.payload.fileClipboardFromRemote` 各自为四态，禁止从总开关、文本或驱动器推断许可。

### 平台方向与暂存边界

以下均为代码路径，x64 与 ARM64 真实桌面均待验。出向指本机到远端，入向指远端到本机。仅普通文件复制，不能剪切或传目录。[入向处理](../src-tauri/src/service/rdp/file_clipboard/worker.rs)在面板确认后分块取齐文件、复核暂存，按各平台的确认要求发布到本机剪贴板，复核成功后才返回 `clipboardReady`。暂存独立于 RDPDR 交换区，撤销、失效或到期只回收本次提供的资源。须在有效期内粘贴。

- **[Windows](../src-tauri/src/service/rdp/file_clipboard/windows.rs) 双向。** 出向识别 `CF_HDROP` 和 `Preferred DropEffect`，仅接受复制或复制兼容快捷方式的标志值 1、5，拒绝移动、自有标记和不安全来源。入向使用[独立暂存目录](../src-tauri/src/service/rdp/file_clipboard/windows/stage.rs)，要求卷支持持久 ACL，限定当前用户访问并以句柄关闭删除。锁内核对序列号后写入复制列表，复查所有者、私有标记与序列号。只有仍持有本次内容才尝试清空，不能删除后来复制的内容。
- **[macOS](../src-tauri/src/service/rdp/file_clipboard/macos.rs) 有条件双向。** 出向由 [AppKit](../src-tauri/src/service/rdp/file_clipboard/macos/appkit.rs)读取 Finder 的逐项 `public.file-url` 并复核 `changeCount`。只接受启用属主检查、非自动挂载的本机 APFS 上可核实的单链接普通文件。拒绝别名、链接、网络或外卷入口及路径不符项。入向另需原生确认窗口和私有暂存，任一不可用时最多仅出向。
- **[Linux 本机 X11](../src-tauri/src/service/rdp/file_clipboard/linux/display.rs) 有条件双向。** 以实际 GTK/GDK X11 显示为准，每次提供独立连接，核对本地 Unix socket 对端、屏幕和根窗口，要求 XFixes 协商主版本 1–5。Wayland、XWayland、远程显示或身份无法核实均禁用，不通过改环境绕过。安装与能力检查不读取选择内容。XFixes 监测所有者变化，同窗重新取得选择也会使旧引用失效。
  - [格式](../src-tauri/src/service/rdp/file_clipboard/linux/formats.rs)仅处理 `CLIPBOARD` 中本机 `file:///` 列表，识别 `text/uri-list`、`x-special/gnome-copied-files` 和 `application/x-kde4-urilist`。各列表顺序与内容须一致，GNOME 仅 `copy`，KDE 剪切标志若存在须为 `0`。拒绝 `.desktop`、`.directory`。[X11 转换](../src-tauri/src/service/rdp/file_clipboard/linux/wire.rs)只收发单次完整属性，不支持 `INCR` 增量传输。目标列表最多 128 项，单份文件列表最多 96 KiB，发布还须符合 X 服务端单请求上限。截断、超限或类型不符即失败。此限制针对列表，文件内容另走 CLIPRDR 分块。
  - [本机文件检查](../src-tauri/src/service/rdp/file_clipboard/unix.rs)限定 ext 系列、Btrfs、tmpfs、XFS。入向另需已有的 `/run/user/<有效 UID>`，属主为当前有效用户，权限严格为 `0700`。预检不满足时最多仅出向。每次确认后独立创建 [0700 目录和 0600 文件](../src-tauri/src/service/rdp/file_clipboard/unix/stage.rs)，写完回读核对 SHA-256。以原选择时间戳申请所有权，同时核对 XFixes 通知和实际所有者。结束时关闭专用连接，按句柄和身份清理自建条目，不递归删除或抢回新选择。

### macOS Finder 入向确认 · 已接线待验

- [能力检查](../src-tauri/src/service/rdp/file_clipboard.rs)在 macOS 入向可用时附加 HTTP `fileClipboardNativeCopyConfirmation:true`，只提示交互方式。仍需用户授权且远端入向为 `allowed`。注册时检查 AppKit 接口与系统提供的用户临时目录，不读取剪贴板内容。只接受当前有效用户所有、权限 `0700` 的 `/private/var/folders/<分区>/<用户目录>/T`，不采信 `TMPDIR`。在本机 APFS 上独立[暂存](../src-tauri/src/service/rdp/file_clipboard/unix/stage.rs)并校验，拒绝 `.alias`、`.fileloc`、`.inetloc`、`.webloc` 等入口。
- 面板复核清单后确认仅启动接收。备齐后在原控制窗附加[原生确认框](../src-tauri/src/service/rdp/file_clipboard/macos/sheet.rs)，告知文件数及将替换当前剪贴板。**默认取消，回车也取消**。仅显式点击「复制到本机剪贴板」才在主线程同步执行一次复制，后台不能代点。接收、暂存、弹框等待和发布共用 commit 的 26 秒，弹框不续期。前端等待上限仍为 30 秒。
- 发布前须保持原窗口、会话、控制代次、许可和引用有效。弹框期间应用退到后台、父窗关闭或最小化、弹框失焦或关闭、剪贴板变化、失权、取消及超时会中断，重新聚焦或迟到点击不能恢复。点击时还须弹框可见且获焦、会话可交互。成功后可切到 Finder 粘贴，须在引用到期或断开前完成并核实目标。`clipboardReady` 仅证明本机剪贴板发布成功。
- **并发限制**。AppKit 没有按 `changeCount` 原子判断并替换的接口。代码在清空和写入前复核计数、授权与期限，写后按顺序核对全部文件 URL、数量、私有批次标记及计数。最后检查与 `clearContents` 之间仍可能覆盖其他程序刚复制的内容，清空后失败也可能留下空剪贴板。失败不重试、不恢复旧内容、不再次清空。失效时只清理本批暂存，剪贴板上的文件引用可能已无法使用。

### 首次出向与四态

以下为本批接入契约。正常出向仍可凭 `allowed` 发起，入向始终要求该方向显式 `allowed`。首次出向只增加用户主动尝试的入口，不增加第五种状态，也不授予权限。

- 仅当前受信任的直接控制桌面窗、用户明确授权本地出向、v1 版本和方向回显核对一致、当前租约 `epoch` 有效、`revision` 为正且无拒绝或失效时，Rust 才可依据最新同租约 `fileClipboardState` 中严格的 `fileClipboardToRemote === "unknown"` 和 `offerTransportReady === true`，向当前主控发送同一份 WS `capabilities.payload` 中的 `{fileClipboardToRemote:"unknown",fileClipboardCanAttemptToRemote:true}`。私有就绪位、租约和版本戳不得透传。
- 其他出向状态均伴随 `fileClipboardCanAttemptToRemote:false`，旧端缺省 false。无关增量保留原状态。涉及任一出向字段时只按同包严格判定，不能拼接旧值。孤立 true、错误类型、`denied`、`negotiating`、预览、旧代次或失效消息均不能开启尝试。提示不能替代本地授权或把 `unknown` 改成 `allowed`。
- 用户点击 prepare 才能读取本机选择供本地复核。**二次确认 commit 后才向远端公布 `FileGroupDescriptorW` 和 `FileContents` 两种格式**，禁止自动探测。每次提交都要等本次文件格式列表匹配的成功 ACK，之后才能向远端提供文件名和内容、返回 `offered`。空列表、文本或先前提供的 ACK 均不算。拒绝即停供，不自动重试。`offered` 仅说明本次已提供粘贴，不能证明目标粘贴成功或策略普遍允许。
- WS 状态与 Tauri 回执可任意先后到达。按当前会话、控制代次和引用关联，Rust 另核对租约与版本。`unknown` 加可尝试转为 `allowed` 时保留有效提交，提示转 false 本身不撤销已获准操作。状态更新不能替代提交回执，迟到回执不能复活已失效引用。失去授权或有效依据立即停供。刷新、重连、交接清除尝试资格和旧引用，等待新证据。仅因切到资源管理器粘贴而失焦须保留已发布提供。

### 主动操作与时限

当前控制窗须在可见、聚焦且已同步的剪贴板面板主动操作。只走 Tauri，每条命令均带 `{sid,controlToken,viewId,generation}`，另加下表字段。后端须独立复核调用窗、代次、授权、最新协商依据和引用有效性。

| 命令 | 附加参数和触发条件 | 精确回执 |
| --- | --- | --- |
| `rdp_file_clipboard_prepare` | `{direction}`。明确点击后才读取当前系统文件选择（`toRemote`）或远端文件列表（`fromRemote`）。首版提示仅普通文件 | `null` 或 `{offerId,count,bytesTotal,names}`。一次性引用，正安全整数条数、非负安全整数总字节、等长安全基名数组供复核，不含路径、文件内容或凭据 |
| `rdp_file_clipboard_commit` | `{offerId,direction}`，用户复核并再次确认 | `{offerId,direction,status}`，引用和方向须一致。`toRemote` 仅 `offered` 表示已供远端粘贴，`fromRemote` 仅 `clipboardReady` 表示已放本机剪贴板供粘贴。均不代表落盘 |
| `rdp_file_clipboard_cancel` | `{offerId}`，取消本次待确认、处理中或已发布的提供 | 幂等返回 `true`，不得清空后来替换的剪贴板内容 |

Helper 每会话一次只维护一个引用、一个在途读取。每批最多 64 个普通文件，单项 256 MiB、合计 1 GiB。清单、格式发布或单次读取各等 10 秒，用户复核限 60 秒，提交起有效 5 分钟。Rust 的 prepare 与 commit 各限 26 秒，入向 commit 包含取齐和发布，不能据容量上限保证按时完成。每条前端等待 30 秒，结果不明先检查，不自动重试。新选择、剪贴板变化、控制端切换或断开使旧引用失效，后端回收关联资源。WS `fileClipboardEnded.payload` 精确为 `{offerId,reason}`，原因仅 `changed`、`canceled`、`expired`、`failed`。事件早于 prepare 回执也只按当前引用精确匹配。

## 额外目录映射

每次连接默认不映射。仅桌面主窗可在登录前选一个目录。前端要求 `directoryMappingVersion === 1`，且 `directoryMappingReadOnly`、`fileTransfer`、`handover` 均为 `true`。[宿主](../src-tauri/src/service/rdp/mod.rs)检查 Helper、文件开关、桌面命令初始化和平台条件。公共能力版本仍为 1，选择默认只读。额外写入条件见[受限新建文件](#受限新建文件)。只读条件不足时禁用映射。Web 和独立 server 不提供此入口，映射无需同时授权交换区或剪贴板。

### 选择与绑定

以下以 v1 为例。v2 的选择请求、选择回执和绑定回执均将 `mode` 换为 `readWrite`。

1. `rdp_mapping_choose({hostId,mode:"readOnly"})` 仅接受正安全整数主机 ID。原生选目录后，确认框显示本机真实路径、目标主机和账号、远端名称与风险。远端可列出并复制整个授权树内符合条件的文件，包括后续新增文件。取消返回 `null`，确认后返回 `{mappingId,remoteName:"AShellDir",mode:"readOnly"}`，绝对路径不交给 JS。
2. 选择票据限同窗一次使用，签发后 300 秒过期。主机变化、撤回或回执过时时调用 `rdp_mapping_discard({mappingId})`，幂等返回 `true`。它只释放同窗待选记录，不能撤销已绑定的设备。
3. HTTP 创建会话不增加映射字段。首次 attach 前调用 `rdp_mapping_bind({sid,controlToken,mappingId})`。Rust 在绑定期间阻止接入，核对同窗、目标身份、目录对象、控制权和未启动会话的首张有效票据，成功返回 `{remoteName:"AShellDir",mode:"readOnly",status:"bound"}`。前端等待 8 秒，接入票据有效 15 秒。绑定失败或超时停止接入并请求关闭新会话，迟到回执不触发重连。

### 本机目录限制

[Rust 目录遍历](../src-tauri/src/service/rdp/mapping/tree.rs)保留从根到所选目录的句柄，按单个名称逐级打开并复核身份。禁止选择卷根，拒绝路径越界、链接跳转、多硬链接文件、特殊文件及授权目录下的跨卷访问。身份或路径无法确认时拒绝访问。[平台检查](../src-tauri/src/service/rdp/mapping/platform.rs)另有限制。

| 平台 | 只读条件与拒绝范围 |
| --- | --- |
| Windows | 本机盘符路径、NTFS，最终规范路径须逐字匹配。拒绝网络盘、重解析点、设备、离线或按需召回占位项及路径别名 |
| Linux | 要求 `openat2` 和 `/proc/self/fd` 路径核验。生产仅接受 ext 系列、Btrfs、tmpfs、XFS。授权目录下禁止跨挂载点，包括同卷绑定挂载。OverlayFS 仅测试配置放行 |
| macOS | 仅本机 APFS，按文件描述符核对实际路径。拒绝自动挂载、忽略所有权的卷、无数据占位项和 Finder 替身 |

### 设备许可与撤销

- 未绑定时省略 `connect.payload.directoryMapping`，保留原交换盘行为。绑定后[宿主](../src-tauri/src/service/rdp/mapping.rs)按[私有协议](../crates/ashell-rdp/README.md#fil-0105-额外目录映射私有协议-v1-与-v2)发送 v1 `{version:1,epoch,mode:"readOnly",remoteName:"AShellDir"}` 或 v2 `{version:2,epoch,mode:"readWrite",remoteName:"AShellDir",writeScope:"createFiles"}`，不发送选择票据、目录路径或系统句柄。旧 Helper 不兼容、`ready` 缺失或回显不匹配时关闭，不自动去掉映射重试。
- [独立设备](../crates/ashell-rdp/mapping.h)的 DeviceData 为 `AShellDir` 加终止零，PreferredDosName 为补零的 `ASHDIR`。远端可能显示任一名称，命令回执只认全名。绑定与 Helper 回显均不能证明远端允许。控制窗按 `ownership.payload.directoryMappingMode` 核对模式，按 `capabilities.payload.directoryMapping` 显示四态。只有当前租约对应的独立设备获准且未失效才按所选模式提供访问。交换盘许可不能代替映射许可。移窗沿用同一会话，交接或恢复后重新核对状态。
- 协商中或拒绝后仍可撤销。先提醒取回文件、断开和清空交换区，再由控制窗调用 `DELETE /sessions/{sid}`。Rust 先停止供应、取消在途工作并回收句柄，Helper 就绪时尝试发送 `directoryMappingRevoke`，随会话关闭回收。仅关闭成功才确认撤销，失败保留主动断开入口。重连须重新选择。原目录不参与清理，已交付的数据无法收回。

### 受限新建文件

对应[规格 §5.2、§5.3 与 SEC-03](./FreeRDP-wgpu.spec.md)。

- **权限与风险**。v2 `createFiles` 允许读取，并仅在已授权目录及其已有子目录内新建普通文件。授权前须明确告知远端可在本机创建真实文件并消耗空间，已成功创建的文件在断开后仍保留。勿对不可信主机或敏感目录开放。
- **能力门槛**。仅桌面在原有只读条件全部满足且 HTTP `capabilities.directoryMappingWrite === true` 与 `capabilities.directoryMappingWriteScope === "createFiles"` 同时精确成立时显示写入选择。缺失、错型或未知范围均只保留原本可用的只读选项。Web / Server 禁用。已请求写入时条件失效须停止绑定或接入，不自动降为只读。
- **选择与绑定**。沿用 `rdp_mapping_choose`、`rdp_mapping_discard`、`rdp_mapping_bind` 和原有严格回执。模式只允许 `readOnly` 或 `readWrite`。写入须在本机原生界面二次明确确认（默认拒绝）目标主机、真实目录、权限和风险。选择、一次票、绑定回执及 WS `ownership.payload.directoryMappingMode` 须与本次模式一致。远端独立设备许可与本机授权分别核对，任何一方都不能代替另一方。撤销立即停用，重连不继承授权。
- **原件保护**。禁止覆盖、截断、改名、删除已有文件、改属性和新建目录。重名或并发抢占目标名时保留原件并返回冲突，不自动改名。逐次核对会话、权限、实际目录和文件对象，持续检查容量与配额。写完再无覆盖发布。取消、失权、断开或失败时停止后续写入，只清理本次未完成片段。远端文件管理器负责其复制进度与取消，按实际完成阶段记录结果。
- **[写入与发布](../src-tauri/src/service/rdp/mapping/tree/write.rs)**。从零连续写入，每块 1–65536 字节，正常关闭并通过长度检查才发布。允许空文件，无声明长度时无法证明远端源长度。拒绝点开头的路径分量及 `desktop.ini`、`autorun.inf`、`thumbs.db`。已进入系统发布调用的结果无法保证回滚，`unconfirmed` 表示可能已发布，先检查本机，禁止自动重试或删除。
- **额度**。沿用本机配置的更低限额，映射单独累计。单文件最多 256 MiB，每会话最多 1 GiB、512 次成功暂存，同时最多 2 个待关闭文件。失败写入仍消耗字节预算。无数据进展 60 秒或总计 15 分钟释放暂存。
- **平台**。在上述目录检查基础上，Windows 需本机 NTFS 排他暂存及句柄无覆盖改名，Linux 需 `O_TMPFILE` 与 `linkat`，macOS 需与私有暂存同卷且可安全克隆的本机 APFS。条件不足即拒绝，不转入交换区。

## 同版集中待验

按[集中清单](./rdp-acceptance.md#集中待验清单)统一构建。下表每行在 Windows、Linux、macOS 分别留证，每列还需覆盖 x64 和 ARM64。记录冻结摘要、能力、脱敏事件、任务与最终回执、内容摘要和清理结果。缺平台、权限或配套实现记待验或受阻，模拟用例不能代替实机。

| 编号及三平台共同条件 | Windows | Linux | macOS |
| --- | --- | --- | --- |
| AT-07 双向空文件、中文名、多层目录、同名和限额内大文件，对比结构、长度、摘要，分开记录交换区、另存和远端最终复制 | 重解析点、同名不覆盖 | 关闭戳、匿名发布与不支持的文件系统 | 实测 `driveClose` 普通文件就绪与失效，另验目录 ZIP、同卷 APFS 与跨卷拒绝 |
| AT-08 双向真实粘贴，单禁文件剪贴板、单禁驱动器、双禁，文本权限不扩大 | 资源管理器双向、剪切拒绝及所有权变化 | 本机 X11 文件管理器双向、无私有暂存时仅出向、INCR 拒绝、Wayland/XWayland 禁用 | Finder 真实双向、原生确认与默认取消、私有暂存或确认框不可用时仅出向 |
| AT-09 取消、磁盘不足、超限、写入中、中断、断开及进程异常，核对错误、半成品不可取、原件完整和清理 | 排他句柄释放 | 匿名暂存释放 | 租约回收、克隆后不确定回执、原生确认超时及剪贴板并发替换 |
| AT-10 双会话同名、交接票据与旧引用失效、独立设备名与许可、只读拒写、条件不足时隐藏写入入口及越权请求拒绝、撤销立即生效 | 重解析点越界拒绝 | 符号链接越界拒绝 | 目录授权范围及链接越界拒绝 |
| AT-12 干净安装，分别关闭 RDP、原生渲染和文件再恢复，核对旧版回退、缺件诊断及其他协议可用 | Windows 配套包 | Linux 私有运行库 | macOS 配套应用与系统授权 |

- **AT-09** 分别在准备、复核、传输和待粘贴时尝试断开、重连、关闭标签及撤销，覆盖仅启用文件剪贴板的会话。取消断开后核对可继续操作，确认丢弃后核对回收。另验提示期间换控制端、Finder 弹框失焦、重复点击、临期与清空前后并发复制，记录实际剪贴板结果，不能据一次成功推断原子性。
- **AT-10 受限新建实机待验** 用真实远端文件管理器检查能力双条件、原生二次确认取消、模式不符和禁止降级。覆盖授权根与已有子目录新建、同名抢占、全部禁止操作、链接替换、跨会话和撤销后旧句柄。结合 AT-09 验证写入中取消、空间不足、失权与断开，逐项比对原件摘要、残片清理和成功新文件保留。
