# XC-MCP-Next 1.4.0 原生 DLL

一个 C++ `plug_xcmcp.dll` 提供 92 个 MCP 工具。不包含、释放或调用 Python；无需 CLI、解释器缓存或工作区后台服务。编译由 DLL 直接启动专属 IDE/MSVC，运行交互和截图使用 Win32/WIC。

## 安装

1. 保存工程，关闭需要更新的 IDE。
2. 将包中的 `plug_xcmcp.dll` 放入 `<IDE>/data/plug`，旧 DLL 可先备份到插件目录外。
3. 重启 IDE，约 6 秒后在输出窗格找到 MCP 地址。
4. 客户端配置 Streamable HTTP，填写实际地址。单实例通常使用 `http://127.0.0.1:18766/mcp`。
5. 检查工具列表有 92 项，`xc_status` 返回版本 `1.4.0`、`workspaceBackend: native C++`。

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

## 文件与生命周期

- 发行 DLL：`out/single-dll/plug_xcmcp.dll`
- ZIP：`out/xc-mcp-next-single-dll-win-x64.zip`
- 构建 DLL：`dll/build.ps1` 与 `build.bat` 统一生成 `out/native-dll/plug_xcmcp.dll`，该目录只存放 DLL，均为 92 工具原生版。
- 中间文件与报告：`out/native-dll.build/`，包含 `.obj`、`.lib`、`.exp`、构建 JSON 和二进制审计 JSON。
- 证据：ZIP 中的 `verification/`，包含与 DLL 哈希对应的报告、请求/响应和截图。

`OnInitPlug` / `OnPlugInit` 共用一次初始化，重复调用不会多开一个 HTTP 服务。退出时先取消延迟启动并等启动线程结束，再拆除 UI、弹窗、日志、工作区及 HTTP 服务。初始化中重入或启动线程自身请求退出时可返回 `FALSE`，不能当作已可卸载；正常退出完成后，再调用任一退出别名不会重复清理。卸载仍应先关闭宿主 IDE，再移走 DLL。

工作区关闭后拒绝新建子进程及登记尚未发布的私有 IDE；清理范围是本 DLL 持有的 Job、私有桌面、临时 IDE 副本及其目录联接，不是机器上的所有 IDE。空闲回收会从本宿主的实例列表移除目标并尝试清理副本。会话 `directory`（含可能留存的 `instance.json`）和用户指定的报告目录不随之删除；不能仅凭记录文件仍存在判定实例在线。

旧版本留下的 Python 缓存不会被本版读取，也不会自动清理。当前实现不会创建解释器缓存。

## 构建与验证

需要 Windows x64、兼容 IDE、MSVC 14.41.34120、Windows SDK 10.0.19041.0。本机验证针对 AMD64 ABI v3；其他 IDE 版本需复验。工作区 ZIP、文本编码、预览与实例边界见仓库 `doc/WORKSPACE.md`。

```powershell
pwsh -File dll/build.ps1 -IdeRoot I:/xcide
pwsh -File dll/verify-native.ps1 -Dll out/native-dll/plug_xcmcp.dll
python -I -B -X utf8 test/test_single_dll_functional.py --dll out/native-dll/plug_xcmcp.dll
pwsh -File dll/package.ps1 -FunctionalReport out/functional/<本次运行>/report.json
```

`-OutputDirectory` 指定 DLL 目录，中间文件和报告放到同级的 `<目录名>.build/`；`-CompileOnly` 仅生成中间文件。二进制审计可用 `-ReportPath` 指定报告路径。打包默认读取同级中间目录的构建报告，兼容旧版 DLL 旁的报告，也支持 `-BuildReport` 显式指定。

Python 仅用于开发测试驱动和参考夹具，DLL 构建、发行和运行均不使用它。测试 IDE 的 PATH 不含 Python，外部 CLI 与 Python 环境被置为无效路径。测试另外采样 IDE 子进程、检查无解释器释放目录，并用原生二进制审计检查导入和解释器标记。

打包脚本只接受当前 DLL SHA-256 对应且 92/92 工具通过的报告。测试覆盖主要正常路径及重点失败路径；断点/监视/书签为工程元数据操作，不代表实时调试器支持。真实弹窗另由专用原生宿主验证。
