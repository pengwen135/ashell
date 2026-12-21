# Windows x64 RDP 回环互通测试

2026-12-21 历史分项记录。Windows x64、FreeRDP 3.35.0 专用 SDK 下，产品 Helper 已从真实 NLA 登录进入合成桌面。不同快照分别检查了自签证书拒绝、仅本次、取消、错误密码、首帧像素、ACK、键鼠、双向文本及文件内容。Rust 父进程另行验证了私有模块启动链和指纹复用。正式包原生 SSPI 登录和实际许可证交换尚未验证。本次仅核对已有记录，整合版见[集中待验清单](./rdp-acceptance.md#集中待验清单)。以下新增证据路径均相对 `D:/tools/ashell-rdp-build/`。

## 同名文件与交接

**AT-07 / AT-09 历史子项。** `ui-collision-7ae523/` 的 `frozen.txt`、`checked.txt`、`router-hashes.txt` 可对照源码和隔离路由副本。三份路由副本的 `files.rs` 摘要相同，前端语言和 Helper 类型按日志分别判读。

| 日志 | Chrome 159.0.8154.108 场景 | 已观察到的结果 |
| --- | --- | --- |
| `zh.log` | 中文，Axum + 合成 IPC | `项目/中文二级/同名.bin` 保留，第二份为 `f0653792-同名.bin` |
| `en.log` | 英文，同一中文路径，Axum + 合成 IPC | 第二份为 `54bbb7e6-同名.bin`，前缀是这轮结果，复现时不固定 |
| `files.log` | 另跑 `--loopback --files`，产品 Helper + 真实回环 peer | 甲、乙两个目录分别有同名文件。5 PUT、2 GET、7 个完成任务、10 个 RDPDR 文件，ZIP 8,394,115 B，9 个成员含空目录 |

前两轮各 4 个独立 PUT、3 次放置、1 次冲突。按[同名断言](../scripts/test-rdp-ui-placement.mjs)核对 `placedPath`、UNC 展示与字节，移窗和收回后两次回读路径一致，没有重放。1,024 字节路径不能再加前缀时第二次 PUT 返回 409，首份内容保留，失败任务无 `placedPath`。三轮均在清理配置前确认交换区、Helper 临时目录和租约清空。真实 RDPDR 那轮没有验证同目录冲突，也没有观察远端用户复制到最终位置。

## 浏览器光标与交接

**AT-04 / AT-05 / AT-06 历史子项。** 以下均为专用非 SSPI SDK、真实回环 peer、产品 Helper、Axum/WSS 与 Vue。Chrome 159.0.8154.108 中文，Edge 159.0.4402.55 英文。这里的独立窗口是浏览器窗口。

- `cursor-ui-7gvobdhk/{chrome,edge}.log` 对应 `snapshot.sha256`、`cursor.sha256`、`screenshots.sha256`。两轮各一次登录，初始桌面 2 帧、2 ACK。新增 RGBA、定位到 (171,93)、隐藏、默认及缓存恢复逐步核对 61,440 像素，纯光标变化增加 0 帧、0 ACK。
- `cursor-win-5867792b/` 单列 `snapshot.sha256`、`reuse.sha256`、`verified.sha256`。两批清单的 Helper、peer 摘要一致，后批记录复用输入，不计第二次冷建。`chrome.log`、`edge.log` 是单窗记录，交接以 `handover-chrome.log`、`handover-edge.log` 为准。各一次 NLA、两条 WSS，控制代次 1→2→3，画面 epoch 1→2→3→4。预览时未收到光标消息或显示 Vue 覆盖层，激活后收到最新热点 (3,5) 和位置 (171,93)。移窗、隐藏、默认、缓存、移动、归还和标签刷新后，主窗帧/ACK 为 5/5，独立窗 2/2，纯光标变化没有额外帧或 ACK。两浏览器均记录回收完成。

以上不能验证原生 DX12 光标、系统指针、焦点和拖出行为，交接时也没有并发文件传输。原生版本协商与离屏结果见[原生光标版本边界](./rdp-acceptance.md#原生光标版本边界)。

### 集中复现入口

仅供整合后在独占冻结副本使用。按下节准备私有离线依赖、临时配置和已核验的 Wasm。使用专用回环 SDK，限制并行，各场景串行，保留各自日志和摘要，不向历史目录写入。

- [浏览器入口](../scripts/test-rdp-ui.mjs)以 `node scripts/test-rdp-ui.mjs <Wasm目录> --axum --placement` 跑中文，英文追加 `--en`。设独占 `RDP_UI_TMP` 和指向专用 SDK 的 `ucrt64/lib` 隔离副本的 `RDP_UI_RUNTIME`。真实文件另跑 `--loopback --files` 替换上述模式。仅可用本批 `RDP_UI_TMP` 下的 `rdp-vue-*/target` 作为 `RDP_UI_TARGET` 增量复用，记录实际编译和二进制摘要。
- [真实光标入口](../scripts/rdp-loopback/cursor-ui.py)用 `python -B -s -u scripts/rdp-loopback/cursor-ui.py`，交接另加 `--handover`。两种模式各生成独立适配副本并构建，单次调用在 Chrome 和已安装的 Edge 间复用路由。逐一查验浏览器日志，缺 Edge 则列待验。[交接断言](../scripts/rdp-loopback/cursor-handover.mjs)与合成 WSS 的 `--cursor` 分开计。

## AT-07 浏览器文件回环（2026-12-21）

Windows x64 本机使用 [UI 入口](../scripts/test-rdp-ui.mjs) 的 `--loopback --files`。一次性浏览器配置经本机 HTTPS/WSS 代理访问真实 Axum、临时 SQLite 和产品 Go/cgo Helper。仅本次信任临时证书，使用专用 FreeRDP 3.35.0 SDK 及合成 NLA 身份，原生 SSPI、Kerberos 关闭。浏览器后台联网、组件更新和同步禁用，主机解析仅放行 127.0.0.1。未修改系统设置。

1. [文件流程](../scripts/test-rdp-ui-loopback/files.mjs)通过浏览器文件选择器分别选普通文件和整个“项目”文件夹。核对 5 个 UI 发布状态及服务端 placed 任务，再向 peer 发送空文件信号。此前没有 RDPDR 文件完成事件。
2. [专用 peer 构建](../scripts/test-rdp-ui-loopback/build.py)仅在临时副本接入下节的文件回调。peer 从重定向上传区读回 5 个文件，另用独立源创建下载目录并写入 5 个文件。8,388,731 字节的文件两向均传 129 块，读端另有一次 EOF。测试脚本没有直接填充交换区或代发 HTTP 请求。
3. UI 刷新后先下载 from-server.bin，再选“项目”并确认复制完成。确认前没有 ZIP 任务或 ZIP 文件。[落盘校验](../scripts/test-rdp-ui-loopback/files.py)对照合成向量，检查 peer 读回字节及浏览器实际下载。ZIP 严格匹配 9 个成员，含 5 个目录条目和 4 个文件，覆盖空目录、空文件、中文多层路径、甲乙目录同名文件和大文件。核对 CRC、长度、逐字节内容和 SHA-256。双向单文件摘要见下节，ZIP 容器摘要单独记录。

**快照与复现**　专属目录 `D:/tools/ashell-rdp-build/at07-ui-c4a76f`，AShell 0.12.1，Node 24.11.1、Go 1.25.1、Python 3.14 和 Rust GNU。repo 中 371 项源码和配置的 sources.sha256 清单摘要为 `b68fe78427513a32ca99349f57828c20ac48982d87ce25b0db9e6112926958c1`。快照早于同期 scratch 回收和独立窗口改动。rust.log 记录隔离宿主离线构建。首次 chrome.log 在浏览器调试管道握手时超时，尚未建立 RDP 会话。为测试配置预建浏览器和 AppData 子目录后重跑。

| 浏览器 | 结果 | 日志 | 证据子目录 |
| --- | --- | --- | --- |
| Chrome 159.0.8154.108 中文 | 通过 | chrome2.log | tmp/ashell-rdp-ui-OnQECi |
| Edge 159.0.4402.55 英文 | 通过 | edge.log | tmp/ashell-rdp-ui-g5QTIU |

每轮 1 条 WSS、1 次证书决定、7 个唯一完成任务，5 次上传 PUT、2 次内容 GET，无重复或取消。10 个 RDPDR 文件逐一核对成功，另通过 61,440 像素、键鼠、双向文本及 DISP 布局请求检查。主动断开后 peer 退出 0，测试框架清理前交换区、Helper 临时目录和租约均已回收。两轮临时配置、数据库、密钥已清除。各轮在独立路径重新构建，Helper 与 peer 的二进制摘要分别见日志，不作可重现二进制声明。

两份 downloads/from-server.bin 均为 20 字节，downloads/项目.zip 均为 8,394,115 字节，ZIP SHA-256 为 `c02ddc301d6898d5003837d3edc002c4045b79aae89ec297a1c63b8df2bc6a6d`。各目录的 files-published.png、files-returned.png、files-confirm.png 和 loopback-files.png 记录发布、刷新、确认和最终任务。evidence.sha256 索引日志、截图和下载。

本轮只覆盖本机专用 peer 到两种浏览器的正向链路。空目录在 peer 写回的 ZIP 中验证，未验证上传空目录。同名文件位于不同子目录。同目录冲突另见[合成 IPC 记录](#同名文件与交接)。本轮未测真实 Windows Server 用户复制、正式 SSPI 包、其他浏览器及桌面平台。原有负向模式本轮未重跑。

以下为历史命令记录，路径指向原证据，勿原样执行。集中验收时把 `$w` 和 `RDP_UI_TARGET` 换成本批独占路径，在专用离线 PowerShell 中串行执行。新环境需另备源码、node_modules、带 ConPTY 导入库的离线 Cargo 缓存、专用 SDK 和经 SHA256SUMS 校验的 Wasm。两个浏览器分别新建私有运行目录、数据库和 Go 构建缓存。

~~~powershell
$b = 'D:/tools/ashell-rdp-build'
$w = "$b/at07-ui-c4a76f"
Set-Location "$w/repo"
$env:PATH = "$b/ucrt64/bin;$b/rust/bin;D:/tools/go1.25.1/go/bin;$env:PATH"
$env:TEMP = $env:TMP = $env:RDP_UI_TMP = "$w/tmp"
$env:USERPROFILE = $env:HOME = $env:LOCALAPPDATA = $env:APPDATA = "$w/tmp"
$env:CARGO_HOME = "$w/cargo"
$env:CARGO_NET_OFFLINE = 'true'
$env:RDP_UI_TARGET = "$w/tmp/rdp-vue-UqKHbu/target"
$env:RDP_UI_SDK = "$b/loopback"
$env:OPENSSL = "$b/loopback/ucrt64/bin/openssl.exe"
$env:OPENSSL_CONF = "$w/empty.cnf"
$env:RDP_BROWSER = 'C:/Program Files/Google/Chrome/Application/chrome.exe'
node scripts/test-rdp-ui.mjs "$w/wasm" --loopback --files
if ($LASTEXITCODE) { throw 'Chrome AT-07 failed' }
$env:RDP_BROWSER = 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe'
node scripts/test-rdp-ui.mjs "$w/wasm" --loopback --files --en
if ($LASTEXITCODE) { throw 'Edge AT-07 failed' }
~~~

## AT-07 真实 RDPDR 文件回环（2026-12-21）

Windows x64 专用 FreeRDP 3.35.0 SDK，`WITH_NATIVE_SSPI=OFF`、`WITH_KRB5=OFF`。从当时的 26 个 Go/cgo 输入文件快照构建产品 Helper。仅监听 127.0.0.1 随机端口，使用一次性合成身份，核对本次证书指纹、地址和有效期。真实 NLA、驱动器 allowed、画面、键鼠、双向文本检查均完成。Helper 和 peer 均退出 0，两个子进程均已回收，测试临时根和 Helper scratch 均已删除。

[独立入口](../scripts/rdp-loopback/files.py)只在新副本中组合原回环和[专用 peer](../scripts/rdp-loopback/files-peer.h)。两个方向各 5 个文件。脚本只预置上传源和映射目录外的 peer 写入源，下载目录初始为空。peer 用 DriveOpenFile、DriveReadFile 从上传区读取，将响应字节保存到映射外。反向由 peer 用 DriveCreateDirectory 建目录，再以 FILE_CREATE 打开文件并调用 DriveWriteFile 写入下载区。每个文件都等待 DriveCloseFile 完成。退出后按预期路径集合、字节数、逐字节内容和 SHA-256 核对双方文件，全部匹配。

| 相对路径 | 每方向字节 | peer 读上传区 | peer 写下载区 |
| --- | ---: | --- | --- |
| from-client.bin / from-server.bin | 20 | 1 次数据读及 EOF | 1 次写 |
| 项目/甲/空文件.bin | 0 | 请求 1 字节返回 0 | 零字节写完成 |
| 项目/甲/同名.bin | 257 | 1 次数据读及 EOF | 1 次写 |
| 项目/乙/同名.bin | 4,099 | 1 次数据读及 EOF | 1 次写 |
| 项目/乙/深层/大文件.bin | 8,388,731 | 129 次数据读及 EOF | 129 次写 |

同名文件在甲、乙两个目录及两个方向共四份，摘要各异。下载区额外确认 peer 创建了 `项目/空目录`。大文件均为 128 块 64 KiB 加 123 字节，两个方向使用不同合成数据。

- 读上传区 SHA-256 为 `c44f02030e0307dffb13ed0f56222726c4f4d3ef2d216eb52315fdb0658da0ca`。
- 写下载区 SHA-256 为 `275ed08c774417286f55e083a932e280683ea18281f0b8bac7a5650db7c52dbd`。

在已有专用 SDK、Go 1.25.1、Python 3.13+ 和 Pillow 的 Windows x64 仓库根目录离线执行。脚本输出独占目录，结果见其中的 files.log。仅运行一次正向连接。

~~~powershell
python -B -u scripts/rdp-loopback/files.py
if ($LASTEXITCODE) { throw 'AT-07 RDPDR fixture failed' }
~~~

本机证据位于 `D:/tools/ashell-rdp-build/at07-fjrqv7sv/`。原输入副本在 inputs，实际编译快照在 source-ou6gfbm2。manifest.json 记录源码和二进制摘要，files.log 记录 10 个完成计数及摘要，日志 SHA-256 为 `88abc29f4686a508c038158ec80d4275765992f29a856a4c6f467fa171aeddbe`。go-tests.log 中 19 项通过，TestSharedPipePeer 跳过。构建日志见 peer-build.log 和 go-build.log，含上游弃用警告。

**验收边界**　仅确认 peer 实际读到上传内容、下载内容已写入交换区。未验收真实 Windows 远端用户复制到最终位置、浏览器或桌面取回、同目录冲突策略、限额拒绝、正式 SSPI 包及其他平台。AT-07 整项仍需端到端验收。

## INP-01 浏览器动态分辨率回环（2026-12-21）

在仓库根目录运行 `python -B -u scripts/rdp-loopback/resize-ui.py`。需要本机已有的 Windows x64 专用 SDK、Go 1.25.1、Rust GNU、离线 Cargo 包缓存、Node 24、前端锁定依赖、已校验的 Wasm 和 Python 3.13+。[独立入口](../scripts/rdp-loopback/resize-ui.py)在仓库外复制源码并派生测试入口，复用原 UI 宿主、证书检查及 peer。每个浏览器独享临时配置、SQLite、证书和合成身份。真实 Vue 经本机 HTTPS/WSS 代理连接 Axum，由产品 Go/cgo Helper 连接 127.0.0.1 的 FreeRDP 3.35.0 合成桌面，禁用原生 SSPI 和 Kerberos。

[验收脚本](../scripts/rdp-loopback/resize-ui.mjs)只给可视区设置随浏览器宽高变化的 CSS 尺寸约束，保留页面工具栏。通过页面“显示”打开动态分辨率，用 Chromium 的设备尺寸接口改变浏览器布局。先短暂经过 288×246，再稳定在 320×252，最后恢复 256×240。观察实际 WSS 请求、peer 收到的 DISP 布局、服务端 DesktopResize 后的重激活和浏览器收到的 resize。检查中间尺寸是否被合并，稳定后有无重复请求。

逐批检查 WSS 画面、代次、序号、基帧、覆盖范围和实际发出的 ACK。每代用浏览器 PNG 截图逐像素比较画布区域，再点击右下角并按下、释放 A、S、D 中对应的一键。peer 检查坐标、扫描码和顺序，在鼠标释放时改写右下角 4×4 区域。检查增量基帧和变化后的整幅截图。日志时间取自测试进程观察点，包含调度和协议开销，截图还包含等待及采集时间。

**续跑结果**　`D:/tools/ashell-rdp-build/inp01-ui-d827_yrt/` 对应 `resize-ui.py`。首次构建在 winpty 环节失败，后续 `rust2.log` 记录 dev 续编 4 分 23 秒生成 ui-router.exe。未证明冷构建通过。

| 日志 | 浏览器 | 请求至 resize，放大 / 恢复 |
| --- | --- | --- |
| `resume-chrome.log` | Chrome 159.0.8154.108 | 540 / 320 ms |
| `resume-edge.log` | Edge 159.0.4402.55 | 532 / 326 ms |

两份日志均为 PASS。每轮仅一次 NLA、WSS、证书和 ready，peer 只收到 320×252 和 256×240 两次布局。三代截图及输入后增量 2→3、5→6、8→9 均核对完成，退出后交换区、Helper 临时目录和租约已清理。仅覆盖专用 SDK 回环，未测正式 SSPI、真实目标或其他浏览器。

## INP-01 单会话桌面尺寸往返（2026-12-21）

在准备好下述 Windows x64 专用离线 SDK 的仓库根目录运行 `python -B -u scripts/rdp-loopback/resize.py`。[独立入口](../scripts/rdp-loopback/resize.py)复制 SDK、工具和当前 Helper 源码到新目录，使用独立 Go 缓存，只在副本中接入[测试 peer](../scripts/rdp-loopback/resize-peer.h)。沿用原回环的 127.0.0.1 随机端口、一次性合成身份和自签证书校验。FreeRDP 3.35.0 关闭原生 SSPI 和 Kerberos。

原 display 场景仍只检查请求。本次在 DISP 允许后，由 peer 主循环按收到的单显示器布局调用 FreeRDP `DesktopResize`，重新激活后重绘。真实 Go/cgo Helper 依次发出一次 ready 和两次 resize。仅观察到一次证书决定、NLA 和 CONNECTED，未重新登录。

| 代次 | 桌面 | 首批全量瓦片 | 完整参考像素 | 扫描码和右下角点击 |
| --- | --- | --- | --- | --- |
| 1 | 256×240 | 4 | 61,440 | 30，(255,239) |
| 2 | 320×240 | 6 | 76,800 | 31，(319,239) |
| 3 | 256×240 | 4 | 61,440 | 32，(255,239) |

每代首批覆盖全部瓦片，基帧为 0。逐批解码，未绘制区域只接受不透明黑色，已绘制行不得回退。三套图案不同，切回时也能识别旧像素。整幅匹配后 ACK 并发送键鼠，peer 验证按下和释放后改写右下角 4×4 像素。脚本核对增量基帧等于刚确认的序号，并重新比较整幅像素。三轮均通过，未观察到旧代帧混入。

实测目录 `D:/tools/ashell-rdp-build/inp01-1ctechy7`，快照 `source-c886klub`。构建摘要见 `manifest.json`，`resize.log` 记录三幅 RGBA 的 SHA-256 和连续 9 批帧，基帧 2、5、8 分别对应点击后的增量 3、6、9。两个进程均退出 0，Helper scratch 和临时会话目录已清除。`go-tests.log` 记录 19 项通过，依赖 Rust 父进程的 TestSharedPipePeer 跳过。

覆盖 Helper 二进制管道与合成桌面。未运行 Rust 父进程、共享内存帧、浏览器、原生渲染或正式 Windows Server，未测高度变化、多屏和连续快速调整。

## FIL-05 和 INP-01 会话能力回归（2026-12-21）

本轮使用独立的 target-backend/cap-loop，保留了原 loopback 目录的 SDK、manifest 和测试记录。使用当前源码、Go 1.25.1 和专用 FreeRDP 3.35.0，在 Windows x64 通过了以下场景。能力字段和兼容规则见 [Helper README](../crates/ashell-rdp/README.md#会话能力)。

| 场景 | 产品管道和 peer 实测 |
| --- | --- |
| 仅本次 | ready 后、首帧前收到完整快照。驱动器从 unknown 进入 negotiating，再由设备应答变为 allowed。文本在 MonitorReady 后变为 allowed。双向文件逐字节匹配，双向文本、键鼠、首屏 61,440 像素和 ACK 通过 |
| drive-denied | peer 对 AShell 文件系统设备返回 ERROR_ACCESS_DENIED。收到 fileTransfer=false、fileTransferState=denied，下载目录无新增文件，文本和桌面仍可用 |
| silent | 两个静态通道均加入，peer 不启动重定向服务。文件和文本都保持 null，键鼠、画面和 ACK 正常 |
| display | peer 在动态通道就绪后发出 DISP 能力。dynamicResolution 从 false 转为 true，peer 收到主显示器 320×240 布局请求。peer 未实际切换桌面尺寸，未验证远端重绘 |
| 证书拒绝、取消和错误密码 | 均未激活桌面，未上报会话能力，保留原错误码、进程退出及清理检查 |

Rust 父进程回环保留原来的三种证书检查，增加一次授权驱动器和单向文本的真实登录。校验发给控制视图的快照、实际文件内容和 ACK。单元测试另外覆盖缺字段、错误类型、互相矛盾的状态、拒绝后的上传与取回、控制权交接和断线恢复。独立 C 测试检查通道、设备名、设备 ID、应答长度、重复应答和原回调透传。

本轮最终源码快照为 target-backend/cap-loop/source-7ri6m32e，清单与脱敏日志为该副本下的 manifest.json 和 caps-sdk.log。未修改原 loopback/manifest.json。基准和正式包检查会核验 peer 源码摘要，旧 manifest 不能与新 peer 混用。

复测现有副本可直接使用下面的 PowerShell 命令。

~~~powershell
$work = 'D:/tools/ashell-rdp-build/target-backend/cap-loop'
$files = (Get-Content "$work/manifest.json" -Raw | ConvertFrom-Json).PSObject.Properties.Name
$env:ASHELL_RDP_TEST_LOOPBACK = Join-Path $work ($files | Where-Object { $_ -like 'source-*/run.py' })
python -B $env:ASHELL_RDP_TEST_LOOPBACK sdk
if ($LASTEXITCODE) { throw 'session capability loopback failed' }
~~~

从源码重建时，先在空的 target-backend/cap-loop 下放置已验证专用 SDK 的 sdk、ucrt64、build/CMakeCache.txt、windows.cmake 和 freerdp-3.35.0.tar.gz 副本。在仓库根目录执行以下命令，再运行上面的复测命令。仅更改本次 Python 进程中的构建位置。独立副本中已有的 bin、日志和清单会被更新。

~~~powershell
$env:PATH = "D:/tools/go1.25.1/go/bin;$env:PATH"
@'
import pathlib, runpy, sys
work = pathlib.Path("D:/tools/ashell-rdp-build/target-backend/cap-loop")
main = runpy.run_path("scripts/rdp-loopback/build.py")["main"]
g = main.__globals__
g.update(WORK=work, SDK=work/"sdk", TOOLS=work/"ucrt64", BIN=work/"bin")
g["run"].__kwdefaults__["cwd"] = work
sys.argv = ["build.py", "--sdk-ready"]
main()
'@ | python -B -
if ($LASTEXITCODE) { throw 'isolated build failed' }
~~~

## 正式 Windows x64 Helper 包的单次检查（2026-12-21）

本轮正式 SDK 已验证原生 SSPI 接口和证书拒绝路径。**正式包的 NLA 登录及登录后功能仍未验证**。下文专用 SDK 的成功记录和旧快照排障证据保留，分别对应不同构建。

在仓库根目录使用本机 Windows x64 PowerShell、Python 3.14 和已有 Pillow。需保留 D:\tools\go1.25.1\go、D:\tools\ashell-rdp-build 下已核验的 ops-runtime/sdkwork、ops-runtime/final/rdp-manifest.json 和 loopback 的 SDK、构建配置及清单。每次复现都会在 ops-packaged 下新建独立 run-* 目录，产生一次本机连接。无需提供用户名、密码或地址。

~~~powershell
python -B scripts/rdp-loopback/packaged.py
~~~

1. 复制当前 crates/ashell-rdp、构建脚本和正式 SDK，使用独立 Go 缓存，禁用模块下载。执行 rdp-build.py helper --work sdkwork --stage stage --reuse-sdk。对照正式清单核验 DLL、私有 provider 和许可证，再压缩完整 Helper 目录并解压。检查 ZIP、逐文件 SHA-256、x64 PE 和导入闭包。解压包再次通过 rdp-runtime.py 的干净环境启动、EOF、非法 IPC、原生 SSPI 接口、TLS 上下文、default/legacy provider 和许可所需原语检查。此 ZIP 仅含 Helper 交付树，未生成 Tauri 或 NSIS 安装包。
2. 仅服务端使用 loopback 测试 SDK。核对 peer 源码和 DLL 清单，在独立快照编译证书拒绝专用 peer。保留上游回环测试的独占监听、单次 accept、TLS 1.2 下限、仅 NLA 和原有登录身份检查。测试账户库为空，不写认证校验值。OpenSSL 通过匿名管道输出临时私钥，只有公开证书写入临时目录。证书先校验自签签名、IP、有效期和服务端用途。
3. 从 unpacked 启动正式 Helper，按 ipc.rs 清空继承环境并显式指定包内 ossl-modules 与独立 scratch。仅通过匿名管道发送随机合成身份和口令。逐项核对 127.0.0.1、随机端口、证书 SHA-256、主体、颁发者、变更标志、有效期、可固定标志和私有目录结构。只发送 accept=false、remember=false。任何额外 IPC 或 peer 事件、激活、退出码不符、临时目录残留或包内容变化均判失败。

FreeRDP 3.35.0 的 libfreerdp/core/transport.c 在 transport_connect_tls 成功后才创建 NLA 上下文并调用 nla_client_begin。本机无法保证系统原生 SSPI 在认证时完全不接触域服务，因此在证书选择处明确拒绝，未进入凭据认证。没有证据表明正式包缺少依赖。未验证正式包的 NLA、首帧像素、ACK、键鼠、CLIPRDR、RDPDR、登录后销毁、Windows Server 或真实许可交换。

本轮在 D:\tools\ashell-rdp-build\ops-packaged 分阶段执行，随后将相同步骤整理为以上入口，未再次连接。sources.json 与复核时的源码一致。build.log 记录 18 项 Go 测试通过，TestSharedPipePeer 需要 Rust 父进程而跳过。package.log 记录解压检查。reject.log 记录唯一一次连接返回 RDP_CERTIFICATE_REJECTED、closed、EOF 和 peer EXIT，Helper 与 peer 分别退出 1 和 0。两进程、临时目录均已回收，解压包内容未变化。

| 本轮产物 | SHA-256 |
| --- | --- |
| ashell-rdp-windows-x64.zip | aea6c4d44e0d9e36c3c8f38169489568c5e4f228eff8f2fce5e1f2bd917a3a60 |
| unpacked/ashell-rdp.exe | da4d6cd60409d4ca3bc258171d0004307aad917994aea8ccf36c79071a67364e |
| unpacked/ossl-modules/legacy.dll | d639f7416a5a4334f3d9abc55ebca8513e8f17a88af3b311499adb048a2db47b |

## 专用 SDK 的运行边界

仅用于本机合成数据。服务端使用 FreeRDP peer API，每轮独占绑定 127.0.0.1 的端口 0，由系统分配端口。最多接受一次连接，随即关闭监听。只允许 TLS 1.2 及以上的 NLA，不提供纯 TLS、标准 RDP 或其他认证回退。服务端验证认证状态、协商协议和测试身份后才激活。没有屏幕采集、系统剪贴板或系统输入操作。

每轮生成一个临时自签证书和一个随机测试口令。私有匿名管道传递测试身份信息，命令行、环境变量和日志均不保存口令。WinPR 使用会话目录内的独立测试账户文件。TLS 证书使用独立的 OpenSSL 校验签名、期限、用途与 IP，证书事件还要匹配端口、主体、颁发者和 SHA-256 指纹。Python 直接驱动 Helper 时，remember 固定为 false。Rust 集成测试使用一次性 SQLite 库验证记住和变更。不会向系统证书库写入任何内容。

脚本使用 Python 3.13 及以上版本在 Windows 创建访问受限的临时目录。密钥和账户库在重定向目录之外。只共享本轮生成的 share，包含上传和下载两个子目录。服务端仅读写固定测试文件。运行结束后等待或终止本轮子进程，删除会话目录。请勿手工启动 peer.exe、reference.exe 或传入真实凭据。

## 离线复现

在仓库根目录使用 Windows x64 PowerShell。本次使用 Python 3.14、Pillow 12.2.0、Go 1.25.1。工具根目录为 D:\tools\ashell-rdp-build。首次构建需要已有的 freerdp-3.35.0.tar.gz 和 ops\fresh 中与 scripts/rdp-ucrt64.sha256 对应的 MSYS2 归档。脚本核验归档，独立解包到 loopback，生成源码快照、SDK、Go 缓存和二进制。直接回环无需 Cargo、全局安装或网络下载。下述 Rust 启动链另需已缓存依赖和独立构建快照。

```powershell
# 仅在全新的 loopback 工作目录构建 SDK
python -B scripts/rdp-loopback/build.py

# 本机已有专用 SDK，重取当前 Helper 源码并重编时用此命令
python -B scripts/rdp-loopback/build.py --sdk-ready
if ($LASTEXITCODE) { throw 'build failed' }

# 真实产品验收。sdk 不代建 Helper 的私有配置，只提供已核验的测试 SDK 模块
python -B scripts/rdp-loopback/run.py sdk
if ($LASTEXITCODE) { throw 'product loopback failed' }

# 独立客户端对照
python -B scripts/rdp-loopback/run.py reference
if ($LASTEXITCODE) { throw 'reference failed' }

# 负对照，直接启动且不给此 SDK 模块路径，预期退出 1。检查具体原因
python -B scripts/rdp-loopback/run.py baseline
```

构建脚本默认使用独立 SDK。它关闭原生 SSPI、Kerberos、Shadow、代理和平台服务器。FreeRDP 3.35.0 在 Windows 关闭 WITH_NATIVE_SSPI 后会让未使用的 Remote Credential Guard 模块链接 POSIX 依赖，最初链接报 lsa4posix_client_connect 等未定义。windows.cmake 仅为 WinPR 的 TSSSP/tsssp.c 选择其 Windows 编译分支。常规 CredSSP 使用 WinPR，测试不启用 Remote Credential Guard。专用 SDK 与正式 Windows 包的构建配置存在差异，结果不可外推至系统 SSPI、域登录或发布包。

## 修复后产品验收

- **WinPR 配置**。Helper 要求父进程提供绝对 scratch 路径，在初始化前自行创建私有主目录和 AppData 子目录，核对 Windows Shell 解析结果，并显式指定配置和许可证位置。sdk 模式不给 Helper 用户配置变量，peer 单独使用另一目录。收到证书时检查真实目录，退出后检查清理。旧 directories、profile 模式保留用于重现历史诊断，存在外部建目录的竞争，不作修复依据。
- **安全协商**。维持最低 TLS 1.2、NLA、外部证书管理，禁用 TLS-only 和其他回退。按实际 SelectedProtocol 为 PROTOCOL_HYBRID、认证开关、已确认的证书和 FreeRDP 激活结果检查。Confirm Active 后仍可能收到 finalization PDU，直接比较 CONNECTION_STATE_ACTIVE 会误判。使用 SDK 的 freerdp_is_active_state 并检查错误状态。
- **证书**。Python 独立解析并核对 UTC RFC3339 有效期和 SHA-256。Rust 仅对已明确记住且主机、端口、指纹完全匹配的有效证书，在持权视图在线、Helper 验证合格且未报告变更时自动答复。名字、用途、签名、时间异常和旧版缺少验证字段的证书不自动通过。只有明确记住且符合校验要求时，才在 ready 后写入。resize、拒绝、取消和认证失败不创建信任。
- **首帧**。sdk 严格要求 ready 含整数 sharedFrames=1，宽高为 256×240。诊断模式允许旧 Helper 缺少共享能力字段，若提供必须为整数 1。这里测试兼容二进制帧路径。按序号、基帧、覆盖、PNG/RGBA 和几何解码。服务端自顶向下画 20 条，每条 12 行。先核对已画内容与未画区域的黑色像素才 ACK。实测首帧四块完整覆盖，最初 12 行已着色，第二次 ACK 后全部 61,440 个像素匹配。随后按下并释放扫描码 30 和坐标 (51,62) 的鼠标按键。CLIPRDR 双向使用不同文本，RDPDR 两向都按内容验收。

| 产品场景 | 实测 | Helper / peer 退出码 |
| --- | --- | --- |
| 拒绝 | RDP_CERTIFICATE_REJECTED，无激活 | 1 / 0 |
| 仅本次 | NLA、CONNECTED、PAINT、首帧及后续 ACK、键鼠、CLIP_IN/OUT、FILE_IN/OUT 全通过 | 0 / 0 |
| 取消确认 | 无错误、无激活，子进程和 scratch 回收 | 0 / 0 |
| 错误密码 | RDP_AUTHENTICATION_FAILED，无激活，无重试 | 1 / 0 |
| baseline 负对照 | 已进入证书回调，仍报 OpenSSL LEGACY provider failed to load，接受后 RDP_CONNECTION_FAILED，脚本退出 1 | 1 / 0 |

独立 reference 同样通过，退出 0。该对照退出时仍见 peer 的 ERRCONNECT_CONNECT_TRANSPORT_FAILED，不据此宣称协议层优雅断开。

## Windows 父进程启动链

正式包模块需求见 [构建说明](rdp-build.md)。业务侧已在 ipc.rs 接入。能力探测和启动均检查 Helper 同目录的 ossl-modules/legacy.dll，拒绝链接、重解析目录、缺件、非普通文件、错误架构和无效 PE 标识。持有路径句柄直到 Helper 退出。父进程清空继承环境，仅为该子进程将 OPENSSL_MODULES 指向已验证的绝对目录。失败返回 RDP_RUNTIME_UNAVAILABLE。构建阶段另行检查模块完整散列。

在已准备的隔离 Rust 源码快照上执行。以下命令使用本轮专用目录，需先完成上面的 --sdk-ready 构建。运行时给父进程一个无效模块目录，仅作用于本次 PowerShell 进程。解包目录只读检查，不执行正式包。

```powershell
. ./scripts/rdp-env.ps1
$work = 'D:/tools/ashell-rdp-build/loopback'
$env:CARGO_TARGET_DIR = 'D:/tools/ashell-rdp-build/target-backend'
$env:CARGO_PROFILE_DEV_DEBUG = '0'
$env:TEMP = $env:TMP = "$env:CARGO_TARGET_DIR/temp"
$env:OPENSSL_MODULES = "$env:CARGO_TARGET_DIR/non-existent-parent-modules"
$env:ASHELL_RDP_TEST_STAGE = 'D:/tools/ashell-rdp-build/ops-runtime/verify/extracted/AShell'
$files = (Get-Content "$work/manifest.json" -Raw | ConvertFrom-Json).PSObject.Properties.Name
$env:ASHELL_RDP_TEST_LOOPBACK = Join-Path $work ($files | Where-Object { $_ -like 'source-*/run.py' })
Set-Location "$env:CARGO_TARGET_DIR/source"
cargo test --manifest-path src-tauri/Cargo.toml --offline --locked --lib rdp_runtime_ -- --include-ignored --test-threads=1 --nocapture
if ($LASTEXITCODE) { throw 'runtime checks failed' }
cargo test --manifest-path src-tauri/Cargo.toml --offline --locked --lib --no-default-features --features server rdp -- --include-ignored --test-threads=1
```

Rust 测试从清单校验的快照复制产品 Helper 和测试运行库到空临时目录。先移开模块确认启动被拒，恢复后通过实际 ipc::spawn 和 supervise 登录，验证模块不可被改名、父环境保持不变。首次确认并写入指纹，另外两轮按新分配的回环端口在独立测试库预置相同和不同指纹，验证免重复确认及变更重审。三轮均验证 NLA、首帧 ACK 后键盘事件和数据库结果。运维解包目录通过同一预检。另有路径负例覆盖硬链接、Junction、空文件、错误类型与架构。

本轮快照为 loopback/source-_erp_3ir，摘要见 loopback/manifest.json。脱敏结果在 at02-sdk-verified.log、at02-sdk-rerun.log、at02-baseline-rerun.log、at02-reference-rerun.log 和 at02-rust-{desktop,server}.log。cgo 通过 18 项，独立运行时跳过需 Rust 启动的 TestSharedPipePeer。禁用 cgo 测试覆盖率 85.6%，两种模式 go vet 通过。Rust 服务端 42 项、桌面 46 项均通过，包含已显式启用的集成测试。桌面全套另按 [Helper 说明](../crates/ashell-rdp/README.md) 设置 ASHELL_RDP_TEST_PEER，再将首条 Cargo 命令的筛选词改为 rdp。DX12 共享帧使用独立测试图，未在真实回环中验证 Tauri 窗口。

## 修复前的实测结果与定位（保留原始排障证据）

下文的行号、建议和失败结论仅对应旧快照。旧日志、二进制及清单另存于 loopback/before-at02-bfd019e2。

| 模式 | 实测结果 | 证据 |
| --- | --- | --- |
| baseline | 退出 1，证书回调前失败 | ConfigPath missing，ERRCONNECT_PRE_CONNECT_FAILED |
| directories | 退出 1，拒绝证书正确返回 RDP_CERTIFICATE_REJECTED。仅本次信任后未完成 NLA | OpenSSL LEGACY provider failed to load，随后 ERRCONNECT_CONNECT_FAILED |
| profile | 退出 1，证书拒绝和仅本次信任均已验证。服务端确认 NLA、CONNECTED、CLIP_JOINED、DRIVE_JOINED | ERRCONNECT_POST_CONNECT_FAILED，私有管道报告 RDP_CONNECTION_FAILED，随后 closed。未收到 ready |
| reference | 退出 0，独立 FreeRDP 客户端和服务端退出码均为 0 | 实际协商 SELECTED_2_NLA_1_TLS_OPTION_0。像素、按键、鼠标、双向文本和文件均通过 |

1. **配置目录**。crates/ashell-rdp/native.go 第 127–133 行将 USERPROFILE 等指向新建空目录。WinPR 的 winpr/libwinpr/path/shell.c 在 Windows 通过 SHGetKnownFolderPath 查找 RoamingAppData。libfreerdp/core/settings.c 第 1979–1986 行在 LicenseStorePath 和 ConfigPath 都缺失时退出。directories 和 profile 在本轮 Helper 专用 scratch 内创建 AppData/Roaming 和 AppData/Local，这是外部诊断补充，存在创建时序竞争。建议在 Helper 初始化 FreeRDP 前显式准备好私有目录，并核对配置和许可证路径都在临时根下。
2. **运行时模块**。本次 SDK 的 WITH_INTERNAL_MD4、WITH_INTERNAL_RC4 都为 OFF。winpr/libwinpr/utils/ssl.c 第 329–338 行说明了 WinPR 对 OpenSSL provider 的依赖。profile 只给子进程设置 OPENSSL_MODULES，指向校验过的隔离 UCRT64 包内 lib/ossl-modules。服务端各模式始终使用该目录。应在正式 SDK 中评估所需模块及可信的加载位置，按实际 SSPI 后端重新验证。这里没有调整 TLS 安全级别。
3. **协商判断**。crates/ashell-rdp/bridge.c 第 151–153 行禁用 TLS-only 回退，随后第 99–101 行却要求 TlsSecurity 为真。上游 libfreerdp/core/nego.c 第 145–154、313 行的客户端更新只写请求协议、所选协议和协商标志。第 1749 行将 TlsSecurity 设为真的代码位于服务端发送协商响应的函数中。独立客户端同样要求 NLA，实测所选协议 2 为 PROTOCOL_HYBRID，NlaSecurity 为真，TlsSecurity 为假。这与 Helper 失败位置一致。建议保持禁止回退和证书校验，按实际协商的 NLA 协议判断，并让错误码区分配置、认证和桌面初始化失败。当前未直接读取 Helper 内部变量。

### 旧快照的验收界限与复测

profile 的真实 Helper 在两个会话中都返回 closed，退出码为 1，服务端退出码为 0，Helper 已删除自身 scratch。baseline 的空闲监听进程由脚本回收。独立对照在客户端完成数据验证并断开时，服务端还报告 ERRCONNECT_CONNECT_TRANSPORT_FAILED，然后退出 0。已验证进程回收，尚未证明协议层优雅断开。

reference.c 使用独立客户端 API，核对合成桌面 256×240 的全部像素后发送键盘扫描码 30 和坐标 (51,62) 的鼠标按下及释放。服务器确认两种输入，CLIPRDR 两个方向使用不同文本，RDPDR 从上传目录读入固定内容，再写入下载目录并由父进程比较字节。该对照不走 Helper 私有管道，没有验证产品 ACK。

修复后应先运行 baseline。run.py 按小端长度与类型解析真实管道，核对证书、ready、首帧完整覆盖、PNG 或原始 RGBA 瓦片、序号和基帧。只有解码完成才 ACK，且合成像素全部匹配后才发送键鼠。全部检查通过才退出 0。若只有 reference 通过，产品验收仍未完成。

本次最终快照为 loopback/source-1ydjr12y，摘要在 loopback/manifest.json，构建日志为 final-build.log、go-build.log 和 go-tests.log。Go 测试 16 项通过，TestSharedPipePeer 需要 Rust 父进程，跳过 1 项。四份脱敏结果为 baseline-final.log、directories-final.log、profile-final.log 和 reference-final.log，均在隔离目录内。
