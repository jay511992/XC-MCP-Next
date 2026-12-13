# XC-MCP-Next 1.4.0 单 DLL

每个 `plug_xcmcp.dll` 提供 92 个 MCP 工具。C++ 是默认生产后端；Rust 是显式选择的构建后端。两者都是原生 x64 DLL，不包含、释放或调用 Python；无需 CLI、解释器缓存或工作区后台服务。工作区编译由 DLL 直接启动专属 IDE/MSVC，运行交互和截图使用 Win32/WIC。Rust 构建尚不会改变默认的 C++ 发行路径。

## 安装

1. 保存工程，关闭需要更新的 IDE。
2. 将包中的 `plug_xcmcp.dll` 放入 `<IDE>/data/plug`，旧 DLL 可先备份到插件目录外。
3. 重启 IDE，约 6 秒后查看 MCP 地址。Rust 版默认选中「MCP 输出」标签，显示服务地址和请求摘要。切到其他标签后，新请求不会自动切回。也可查看 DLL 同目录的 `xc_mcp_next.log` 或下方的实例登记文件。C++ 版可看输出窗格。
4. 客户端配置 Streamable HTTP，填写实际地址。单实例通常使用 `http://127.0.0.1:18766/mcp`。
5. 检查工具列表有 92 项，`xc_status` 返回版本 `1.4.0`，并确认 `workspaceBackend` 与所安装构建相符：C++ 为 `native C++`，Rust 为 `native Rust`。

```json
{"mcpServers":{"xc-ide":{"type":"http","url":"http://127.0.0.1:18766/mcp"}}}
```

多实例的实际地址见 `%LOCALAPPDATA%/xc-mcp/instances/*.json`，按 PID、工程和 IDE 路径选择。可设置 `X-XC-Instance` 请求头绑定实例；IDE 重启后更新。无需 token。`XC_MCP_INSTANCE_DIR` 可更改登记目录。

## 使用

`xc_*` 操作当前 IDE，包括未保存缓冲；`xcide_*` 处理磁盘工程或本 DLL 创建的私有 IDE。编译前先保存编辑缓冲。工作区调用串行执行，客户端应为编译与运行配置足够的请求超时。

```jsonl
{"name":"xcide_project_open","arguments":{"project_file":"D:/work/Demo/Demo.xcproj","workspace_session":"client_a"}}
{"name":"xcide_project_sources_list","arguments":{"workspace_session":"client_a"}}
{"name":"xcide_build","arguments":{"workspace_session":"client_a","diagnostics":true,"timeout":90}}
```

不同客户端使用不同 `workspace_session`；名称为 1–64 个英文字母、数字、下划线或连字符。具名会话显式选择的工程在重连后仍保留，宿主退出后清空。共享 `default` 会话在未选工程时可临时借用宿主工程，不写选择历史。`workspace_project` / `workspace_ide` 只覆盖本次工程/安装目录；检查、编译另一个工程不改变下一次相对路径操作的目标。

`dry_run` 预览修改；参数和边界以工具 schema 为准。失败通过 MCP `isError` 和正文诊断返回。超时或部分完成后先回读结果。

`xc_build` 只投递当前 IDE 的编译命令。`xcide_build` 会检查编译结束、错误数、新 EXE 及架构。`xc_save_all`、文件打开/新建/导入、菜单保存和重新编译在 IDE 主线程执行。

运行测试需要目标程序接入 C++ `automation_bridge.h`；仓库 `examples/automation_counter` 提供完整示例和协议适配器。截图要求 GDI 绘制，生成 PNG 不使用桌面截屏。私有桌面交互不向用户前台发送键鼠输入。

Rust 版的 `xc_probe_cmd` 只开放已实测的窗格查询。`cmd_id` 固定为 6，`arg0` 可以是项目视图 1001、调试输出 1012 或调试输出编辑器 1101。调用须同时提供 `allow_unsafe=true` 和 `confirm="I-UNDERSTAND-THE-RISK"`。C++ 旧版的命令 20、21 会向其他插件派发事件，Rust 不执行这两种命令。

`xc_reset_parse_count` 会写入 IDE 内部计数。请勿在解析任务运行时调用。Rust 版只在已核实的 IDE 映像和内存页上执行，验收使用空闲的临时 IDE 副本。

## 文件与生命周期

- C++ 发行目录与 ZIP：`out/single-dll/`、`out/xc-mcp-next-single-dll-win-x64.zip`
- Rust 候选包目录与 ZIP：`out/rust-single-dll/`、`out/xc-mcp-next-single-dll-rust-win-x64.zip`
- C++ 构建 DLL：`dll/build.ps1` 默认生成 `out/native-dll/plug_xcmcp.dll`；`build.bat` 仍使用该 C++ 默认构建。
- Rust 构建 DLL：显式传入 `-Backend Rust` 后生成 `out/rust-dll/plug_xcmcp.dll`，使用 Rust 1.75.0、锁定的离线依赖和 `x86_64-pc-windows-msvc` 默认 release 配置。
- 中间文件与报告：分别位于 `out/native-dll.build/` 和 `out/rust-dll.build/`。C++ `.obj`、`.lib`、`.exp` 及 Rust Cargo target 不会写入另一后端目录。
- 证据：ZIP 中的 `verification/`，包含与 DLL 哈希对应的报告、请求/响应和截图。

`OnInitPlug` / `OnPlugInit` 共用一次初始化，重复调用不会多开一个 HTTP 服务。退出时先取消延迟启动并等启动线程结束，再拆除 UI、弹窗、日志、工作区及 HTTP 服务。初始化中重入或启动线程自身请求退出时可返回 `FALSE`，不能当作已可卸载；正常退出完成后，再调用任一退出别名不会重复清理。卸载仍应先关闭宿主 IDE，再移走 DLL。

工作区关闭后拒绝新建子进程及登记尚未发布的私有 IDE；清理范围是本 DLL 持有的 Job、私有桌面、临时 IDE 副本及其目录联接，不是机器上的所有 IDE。空闲回收会从本宿主的实例列表移除目标并尝试清理副本。会话 `directory`（含可能留存的 `instance.json`）和用户指定的报告目录不随之删除；不能仅凭记录文件仍存在判定实例在线。

旧版本留下的 Python 缓存不会被本版读取，也不会自动清理。当前实现不会创建解释器缓存。

## 构建与验证

需要 Windows x64 和兼容 IDE。本机验证针对 AMD64 ABI v3；其他 IDE 版本需复验。C++ 构建还需 MSVC 14.41.34120 与 Windows SDK 10.0.19041.0；Rust 构建需 Rust 1.75.0 和 `x86_64-pc-windows-msvc` target。工作区 ZIP、文本编码、预览与实例边界见仓库 `doc/WORKSPACE.md`。

```powershell
pwsh -File dll/build.ps1 -IdeRoot I:/xcide
pwsh -File dll/verify-native.ps1 -Dll out/native-dll/plug_xcmcp.dll
python -I -B -X utf8 test/test_single_dll_functional.py --dll out/native-dll/plug_xcmcp.dll
pwsh -File dll/package.ps1 -FunctionalReport out/functional/<本次运行>/report.json

# Rust 必须显式选用
pwsh -File dll/build.ps1 -IdeRoot I:/xcide -Backend Rust
pwsh -File dll/verify-native.ps1 -Dll out/rust-dll/plug_xcmcp.dll -Backend Rust
python -X utf8 -B test/test_single_dll_functional.py --backend Rust
python -X utf8 -B dll/verify.py --backend Rust --functional-report out/functional/<Rust 实测运行>/report.json
```

最后一条命令通过单 DLL 验收后自动打包。可用环境变量 `XC_MCP_BACKEND=rust` 或 `cpp` 统一选择后端，命令参数优先。Rust DLL 依赖 Windows 通用运行库和 x64 `VCRUNTIME140.dll`。如系统缺少后者，请安装微软 Visual C++ x64 可再发行组件。

`-OutputDirectory` 指定独立 DLL 目录，中间文件和报告放到同级的 `<目录名>.build/`；`-CompileOnly` 仅适用于 C++。二进制审计可用 `-ReportPath` 指定报告路径。打包默认读取同级中间目录的构建报告，也支持 `-BuildReport` 显式指定。

Python 仅用于开发测试驱动和参考夹具，DLL 构建、发行和运行均不使用它。测试 IDE 的 PATH 不含 Python，外部 CLI 与 Python 环境被置为无效路径。测试另外采样 IDE 子进程、检查无解释器释放目录，并用原生二进制审计检查导入和解释器标记。

打包脚本核对构建后端、当前 DLL SHA-256、92 个唯一工具 schema，以及每个工具至少一次成功的非 dry-run 实测调用。报告和调用证据必须来自待打包的同一 DLL；C++ 与 Rust 包写入不同目录和 ZIP 文件。测试覆盖主要正常路径及重点失败路径；断点/监视/书签为工程元数据操作，不代表实时调试器支持。真实弹窗另由专用原生宿主验证。
