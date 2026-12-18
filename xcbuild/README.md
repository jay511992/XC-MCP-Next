# xcbuild — 定向实例的无界面编译

通过炫彩 IDE 原生 `.xc → C++ → MSVC` 工具链编译工程，返回结构化诊断。`build` 和 `watch` 将自启 IDE 放在独立 Windows 私有桌面，编译窗口及其弹窗不会显示在当前桌面，也不会切换桌面或抢焦点。IDE 进程仍需存在；不修改 IDE exe 或重写翻译器。

1.1.0 起支持多 IDE 实例，**不再按进程名结束所有 IDE，也不再把 18766 在线当作目标就绪**。

## 功能与适用场景

| 功能 | 行为 |
| --- | --- |
| 单次编译 | `build` 加载指定磁盘工程，重启受控 IDE 以重置编译快照，投递编译命令并等待诊断 |
| 后台桌面 | `build/watch` 每轮创建唯一私有桌面，IDE 后续主动显示的窗口和弹窗也留在该桌面 |
| 变更监视 | `watch` 监视源码新增、删除和修改，变更稳定后自动重编译 |
| 多实例选择 | 通过工程完整路径、实例 ID、URL 和登记目录交叉定位；歧义与身份变化明确报错 |
| 结构化诊断 | 解析炫语言语法/语义错误、MSVC 错误/警告、行列号、失败码及编译耗时 |
| 生命周期管理 | 核验 PID、创建时间、exe 和窗口后定向关闭；成功结束释放进程与桌面句柄 |
| 交互保留 | `run` 在当前桌面发送 `compile_all`，成功后保留 IDE，并返回 ID/PID/URL |
| 环境检查 | `doctor` 只读检查 IDE、插件握手、编译工具名称、工程和输出目录，不要求固定工具总数 |

本 CLI 读取磁盘工程，通过已部署的原生插件与 IDE 通信。它是独立的 Python 脚本，不属于发行 DLL 的运行依赖。需要纯原生 MCP 调用时使用 `xcide_build`；其专属 IDE 副本、新 EXE 和架构检查见[主 README](../README.md)。

## 依赖与安装

- 炫彩 IDE 及其可用的 MSVC/SDK。
- 本项目新版 `plug_xcmcp.dll` 已部署到要使用的安装目录 `data/plug`。
- Python 3，仅标准库；2026-11-28 的后台编译验收使用 Python 3.14.8。
- 保留项目目录结构，脚本需要共享模块 `../bridge/instances.py`。

自动从本项目位置定位安装目录，也可显式设置：

```powershell
$env:XC_IDE_ROOT = 'I:\xcide'
python -I -B bridge\instances.py list --json
```

多实例规则、HTTP/stdio 配置、登记目录及免 token 行为详见 [多实例接入](../doc/MULTI_INSTANCE.md)。

## 用法

以下命令在本项目目录运行；也可使用 `xcbuild/xcbuild.bat`：

```powershell
python -I -B xcbuild\xcbuild.py build --project 'C:\work\应用\应用.xcproj' --json
python -I -B xcbuild\xcbuild.py build --project 'C:\work\应用\应用.xcproj' --instance '<目标ID>' --json -v
python -I -B xcbuild\xcbuild.py watch --project 'C:\work\应用\应用.xcproj' --interval 1.5
python -I -B xcbuild\xcbuild.py run --project 'C:\work\应用\应用.xcproj' --json
python -I -B xcbuild\xcbuild.py doctor --instance '<目标ID>'
```

所有子命令支持 `--project`/`-p`、`--instance`、`--url`、`--instance-dir`。它们分别优先于 `XC_MCP_PROJECT`、`XC_MCP_INSTANCE`、`XC_MCP_URL`、`XC_MCP_INSTANCE_DIR`，组合时需同时匹配。选项放在子命令后。

未指定工程时，从当前目录向上寻找 `.xcproj`；同一层有多个工程文件则要求显式指定。工程参数也可来自 `XC_MCP_PROJECT`。

返回码：`0` 成功；`1` 编译失败、结果未能核实或 `doctor` 检查未通过；`2` 参数或执行异常（如身份不符、无法安全关闭）。`build/run --json` 的 stdout 和 stderr 的中文诊断均为 UTF-8，包括 `python -I` 模式。`doctor` 的逐项结果在 stdout，是文本而非 JSON。

### 参数速查

| 参数 | 适用命令 | 默认值与含义 |
| --- | --- | --- |
| `--project` / `-p` | 全部 | 指定 `.xcproj`；未传入时使用 `XC_MCP_PROJECT` 或向上查找 |
| `--instance` | 全部 | 指定实例 ID；可由 `XC_MCP_INSTANCE` 提供，显式 ID 失效时报错 |
| `--url` | 全部 | 指定实例 MCP URL；可由 `XC_MCP_URL` 提供，需与其他条件一致 |
| `--instance-dir` | 全部 | 指定登记目录；可由 `XC_MCP_INSTANCE_DIR` 提供，默认使用当前用户登记目录 |
| `--json` | `build`、`run` | 将结果 JSON 写入 stdout；进度和异常日志仍在 stderr |
| `--verbose` / `-v` | `build` | 显示 IDE 启动用时及工程名称 |
| `--interval` | `watch` | 默认 1.0 秒，必须非负；表示最后一次变更后等待多久才开始编译 |
| `--help` / `-h` | 主命令与各子命令 | 查看对应入口支持的参数 |

`XC_IDE_ROOT` 选择 IDE 安装根目录；需要包含 `炫彩IDE.exe` 和已部署的插件。当前没有 `--background` 开关：`build/watch` 默认后台，`run` 使用当前桌面。也没有命令行 `--timeout` 参数，默认等待预算如下：

| 阶段 | 默认预算 |
| --- | --- |
| 自启 IDE 打开目标工程并登记就绪 | 90 秒 |
| 就绪后的稳定等待 | 9 秒 |
| 编译结果轮询 | 180 秒 |
| 正常关闭目标 IDE | 30 秒 |

实际总耗时包含启动、稳定、编译和清理；各接口调用也有自身的超时，不能把编译轮询预算视为整个命令的严格墙钟上限。

### 变更监视

`watch` 启动时记录源码快照，不立即编译。需要先编译一次时，先执行 `build`，再启动 `watch`。它每约 0.4 秒扫描 `.xc`、`.xh`、`.xcs` 文件的修改时间，忽略 `Debug64`、`Debug`、`Release`、`Release64`、`obj` 和 `.git` 目录。

`--interval` 是连续编辑后的等待时间，不是扫描周期。布局 XML、资源和 `.xcproj` 的修改不会单独触发本版监视器。编译错误会打印诊断并继续等待下一次源码变更；连接、身份或启动异常则停止监视。Ctrl+C 退出时清理自己的 IDE，退出码取最近一次编译结果；尚未编译时返回 0。

### 自动化读取结果

以下示例同时保存结构化结果、诊断日志和退出码：

```powershell
python -I -B xcbuild\xcbuild.py build --project 'D:\work\Demo\Demo.xcproj' --json 1>build-result.json 2>build-stderr.log
$buildExitCode = $LASTEXITCODE
if ($buildExitCode -eq 2) {
    Get-Content -LiteralPath build-stderr.log -Encoding utf8
} else {
    $result = Get-Content -LiteralPath build-result.json -Raw -Encoding utf8 | ConvertFrom-Json
    $result | Select-Object ok, compiled, skipped, errorCount, failCode
}
```

编译失败通常仍有 JSON；参数、启动、身份或清理异常可能只写 stderr。只有 `build/run` 支持 `--json`，不要给 `watch/doctor` 传入该参数。

## 目标选择和生命周期

1. 按工程完整路径、可选 ID/URL 验证目标。明确拒绝连接的旧登记或已确认的身份不符不算匹配；无法读取登记、候选 `/health` 超时等则报发现不完整。即使已有一个响应者，也不取它当唯一目标。
2. 只有确认没有匹配、且未指定 ID/URL，才启动自己管理的新 IDE。发现不完整、存在多个匹配或显式 ID/URL 失效时，在关闭/启动前停止。若知道确切目标，可用 `--instance` 或 `--url` 缩小探测范围。
3. 已有目标只通过已核对的 PID、进程创建时间、exe 路径和 Win32 HWND 定向关闭，并在关闭前复核工程。
4. 只发送该窗口的 `WM_CLOSE`。保存对话框、窗口不符或关闭超时会停止，不强杀、不转而操作另一个同名进程。请提前保存目标 IDE 中的编辑。
5. 新进程设 `XC_MCP_PORT=0`，就绪必须匹配 `CreateProcessW` 创建的确切 PID/创建时间、exe、目标工程和窗口。随后才触发 F7、读取该实例的输出。
6. `build`/`watch` 每次启动前创建唯一私有桌面，通过原生 `STARTUPINFO.lpDesktop` 指定启动位置。窗口核验和定向关闭在该桌面的工作线程执行；正常退出后释放进程与桌面句柄。创建或选择私有桌面失败时直接报错。

`XC_IDE_ROOT` 必须与目标 exe 的安装目录一致；不能借 A 安装的配置关闭 B 安装的 IDE。无身份信息的旧 HTTP 服务可用于兼容读取，但不能用于进程重启管理。

| 命令 | 结束时行为 |
| --- | --- |
| `build` | 在私有桌面编译，结束后关闭自启 IDE 并释放桌面；不恢复被替换的旧进程 PID |
| `watch` | 持续复用同一受控会话，每轮在新的私有桌面定向重启并释放上一轮桌面；退出时清理；路由/启动异常则停止 |
| `run` | 在当前桌面发送 `compile_all`，成功后有意保留用于交互调试的 IDE，并输出其 ID/PID/URL |
| `doctor` | 只读检查安装及已选实例，不启动或结束进程 |

`doctor` 先核对 `/health`、`xc_status` 的握手，再读取同一目标的 `tools/list`；按名称要求 `xc_status`、`xc_get_project`、`xc_build`、`xc_get_output`、`xc_menu_cmd` 齐全。即使总数是 92，缺任一项也会列出缺项；只要五项齐备，额外工具不会导致该项失败。诊断还单列 `Debug64/obj` 是否存在：首次编译前这项可能未通过，不等于插件缺少工具。

独立 MCP 客户端绑定旧进程后，不会自动跳到新进程。需要继续使用重启后的 IDE 时，显式重新建立该客户端的 MCP 连接。

仅设置 `SW_HIDE` 不能保证后台编译：IDE 后续显示窗口时仍可能出现在当前桌面。Python 的 `subprocess.STARTUPINFO` 不转发 `lpDesktop`，因此这里使用标准库 `ctypes` 调用 Win32 `CreateProcessW`。此改动只涉及独立 CLI，发行 DLL 仍为原生 C++ 实现。

CLI 直接启动所选安装中的 IDE，不复制其配置和资源。后台保证适用于本命令创建的私有桌面进程；已有前台目标按上述规则正常关闭后，由新的后台进程完成编译。

`run` 的返回结果来自编译输出，当前实现没有独立核验被调试 EXE 是否成功启动。需要自动验证程序输出、异常和退出码时，应使用原生 `xcide_runtime_run`；需要输入、点击与截图验收时，使用接入测试适配器后的 `xcide_runtime_test`。

## 为什么仍要重启目标 IDE

历史实测表明，IDE 生命周期中的首次 F7 会真实编译，之后可能只打印：

```text
跳过编译, 因为代码无任何改变
```

改磁盘时间、重开文件或重复按 F7 不能可靠复位这个进程内标志。xcbuild 因此每次只重启**目标** IDE，再等待工程加载；其他工程的 IDE 保持运行。初始化通常约 6 秒，另留 9 秒稳定期，实际编译耗时视工程而定。

`build/watch` 使用 `xc_build`，`run` 使用 `xc_menu_cmd(command="compile_all")`。两者都先读新启动的 IDE 输出。若已出现“检查代码失败”“代码检查失败”或解析、检查错误，直接返回失败和现有诊断，避免再次编译清空错误。否则以当前输出为基线，投递一次并检查 JSON-RPC 响应 ID、MCP `isError` 及正文 `ok:true`。投递未得到确认，不采用窗格中的旧成功记录；收到错误后不要自行重发编译命令。

投递后必须有本轮的“编译完成”及其**后续**零错误汇总，同时没有跳过标记、检查或编译失败、错误明细或非零汇总。投递前的输出基线保留到结束：短暂读到空串或旧内容的前缀，不会让随后恢复的旧成功记录变成本轮证据。若窗格改写而非追加，须能辨认出新的完成记录；其后的零错汇总可以与以前相同。无法区分新旧时不报成功。

输出读取超时只在余下预算内重读，不重复投递。窗格报告有内容却返回空文本、单次 UTF-8 采样超过 1 MiB，或已收集本轮输出后窗格被替换时，均拒绝确认成功；如果基线本身读不到，根本不会投递编译。

## 结构化结果

成功示例（ID、PID、端口只是示意）：

```json
{
  "ok": true,
  "skipped": false,
  "compiled": true,
  "failed": false,
  "checkFailed": false,
  "failCode": null,
  "reportedTotal": 0,
  "errorCount": 0,
  "errors": [],
  "project": "应用",
  "projectFile": "C:\\work\\应用\\应用.xcproj",
  "instanceId": "<本轮编译实例 ID>",
  "pid": 12345,
  "url": "http://127.0.0.1:23456/mcp",
  "bootSeconds": 6.3,
  "buildSeconds": 3.0,
  "totalSeconds": 18.6
}
```

`build` 返回时该自启编译实例已经清理；其中 ID/URL 是本次编译的归属证据，不表示它仍在线。

| 字段 | 含义 |
| --- | --- |
| `ok` | 本轮投递已确认，且本轮新增的完整输出满足上述成功条件 |
| `compiled` / `skipped` | 发现本轮完成标记且未失败、未跳过 / 发现跳过标记 |
| `failed` / `checkFailed` | 检测到编译错误或失败标记 / 检测到代码检查或解析错误 |
| `failCode` | IDE 报告的编译失败码；未发现时为 `null` |
| `reportedTotal` | 本轮“共有(N)个错误”和“错误(N)”汇总的最大值；未匹配时也为 0，不宜单独判断成功 |
| `error` / `timedOut` | 无法确认投递或完整结果时查看 `error`；编译轮询预算耗尽时另有 `timedOut:true`，不等于 IDE 已取消命令 |
| `errorCount` | 错误明细数和汇总数取较大值，不包含 MSVC 警告；只有检查失败标记时至少为 1 |
| `errors` | 诊断数组，可包含 `kind`、文件、行列号、消息、MSVC `code/severity` 与附加 `hints` |
| `project` / `projectFile` | `build` 返回的工程名称和完整路径 |
| `instanceId` / `pid` / `url` | 本轮实际执行编译的实例身份和地址 |
| `bootSeconds` / `buildSeconds` / `totalSeconds` | IDE 就绪、编译与结果生成前总耗时；不包含随后清理用时；`run` 不返回 `buildSeconds` |

CLI JSON 不包含原始输出 `raw`；作为 Python 模块调用 `build()` 时，返回字典保留该字段。CLI 的成功判断依据是编译输出，当前不额外检查 EXE 时间戳或 PE 架构；本仓库实机测试会独立核验这些产物。需要接口本身完成产物验收时使用 `xcide_build`。

诊断保留源 `.xc` 行号：

| kind | 原始信号 | 含义 |
| --- | --- | --- |
| `parse` | `解析错误: main.xc(行), 列(起-止)` | 语法/词法错误 |
| `check` | `检查错误: main.xc(行), 列(起-止)` | 语义检查错误 |
| `cpp` | `main.xc(行): 错误 Cxxxx: ...` | MSVC 错误，可附 `hints` |

C++ 编译失败时 IDE 仍可能打印 `错误列表: 错误(0)`，因此同时检查编译完成、失败码及诊断，避免误报成功。

## 常见问题与限制

| 情况 | 原因与处理 |
| --- | --- |
| 编译窗口仍在前台 | 确认运行的是当前脚本的 `build/watch`；`run` 和当前 IDE 的 `xc_build/xc_menu_cmd` 使用其现有桌面 |
| 未保存的修改没有参与编译 | CLI 使用磁盘工程，先在目标 IDE 中保存；关闭时出现保存提示会阻止重启 |
| 创建或选择私有桌面失败 | 命令直接报 Win32 错误；不会转为当前桌面启动。保留 stderr 排查桌面句柄与系统资源 |
| 自启 IDE 提前退出或转交工程 | 命令拒绝绑定其他 PID，检查所选安装、插件是否加载以及该 IDE 的实例启动行为 |
| 90 秒内没有目标登记 | 核对插件安装、工程路径和 `--instance-dir`；读取 stderr 中的自启 PID，不把其他实例的健康响应当作就绪 |
| 关闭超时 | 可能存在未保存编辑、后台提示框或 IDE 无响应；报告错误并保留身份，不自动确认弹窗或强杀 |
| `doctor` 提示缺少编译所需工具 | 使用 `tools/list` 核对列出的缺项；检查是否连接到预期实例及兼容版本。诊断按实际能力判断，不要求工具总数固定为 29 或 92 |
| 编辑资源没有触发 watch | 本版只监视 `.xc/.xh/.xcs` 的磁盘修改时间；资源、布局和工程配置改变后手动执行 `build` |
| 看到“跳过编译” | 该结果不算成功；保留结果检查所选实例与启动状态，不复用旧产物当作本次编译 |

进程身份校验失败时不扩大清理范围。启动或关闭失败可能留下本命令的 IDE；后续处理应依据已记录的 PID、创建时间、安装路径和目标工程，不按进程名批量结束。

## 验证范围

先运行离线回归，无需启动真实 IDE：

```powershell
$env:PI_SCRATCH_DIR = Join-Path $PWD 'out\xcbuild-offline'
New-Item -ItemType Directory -Force -Path $env:PI_SCRATCH_DIR | Out-Null
python -I -B test\test_instances.py
python -I -B -X utf8 test\test_bridge_regressions.py
```

`test_instances.py` 包括严格发现和 `doctor` 的按名能力检查；`test_bridge_regressions.py` 覆盖新旧输出判别、投递失败、超时和 stdio 批次等待预算。要另外运行后台编译实机专项：

```powershell
$env:XCIDE_XCBUILD_LIVE = '1'
$env:XCIDE_SINGLE_DLL = (Resolve-Path 'out/native-dll/plug_xcmcp.dll').Path  # 指向待验的新 DLL
python -B test\test_xcbuild_background.py
```

离线测试覆盖身份校验、桌面创建/启动失败、跨桌面核验失败、关闭超时、连续重启和交互调试行为。实机专项使用隔离 IDE 副本，依赖开发机已安装的 `cli-anything-xcide` 创建测试夹具以及 `out/single-dll/plug_xcmcp.dll`（可由 `XCIDE_SINGLE_DLL` 指定）。覆盖真实 CLI JSON 编译、错误诊断、启动超时后的关闭及连续编译；核对新 x64 PE、私有桌面窗口归属、实例退出，并以 50 毫秒间隔监测当前桌面窗口和前台进程。证据保存在 `out/xcbuild-background/<运行时间>/`。

**2026-11-29 最终 DLL 实机验收：4/4 通过。** `XCIDE_SINGLE_DLL` 指向本次 `final-dll/plug_xcmcp.dll`；四份实机报告的插件 SHA-256 均与[最终原生验证记录](../doc/FUNCTIONAL_VERIFICATION.md#2026-11-29-源码回归)一致。隔离副本在私有桌面运行，共 1,298 次采样，前台占用、输入桌面窗口泄漏、观察器错误均为 0。这四项不含 `run` 的真实调试启动或完整的 `watch` 文件监视场景。本机报告位于 `out/xcbuild-background/20261129-003932-563615de/`；GitHub 上可查[精简结果摘要](../doc/verification/source-regressions-20261129.json)，不提交本机报告或安装包。

2026-11-28 后台修复历史验收：**54 项离线测试、4 项实机测试通过**。最终实机运行目录为 `out/xcbuild-background/20261128-121505-5ae9b11f/`，共 1,301 次采样，前台占用、当前桌面窗口泄漏和监测错误均为 0；测试启动的 IDE 均已退出。该记录针对当时源码，不代表后续变更已复验。当时未做 `run` 的真实调试启动验收，也未执行完整 watch 文件监视实机场景；这两项的控制流程有离线回归。

历史多实例验收完成真实双实例：定向重启并编译隔离工程 A，工程 B 的 PID、当前工程及测试源码 SHA-256 不变，持续响应检查正常。还覆盖进程身份不符、保存提示超时不强杀、启动转交到别的进程不冒认、自启清理及 watch 会话管理的离线回归。

历史多实例命令、次数与实测数据见 [多实例验收记录](../doc/MULTI_INSTANCE_VERIFICATION.md)。原生 DLL 的独立验收见 [1.4.0 验证记录](../doc/FUNCTIONAL_VERIFICATION.md)。
