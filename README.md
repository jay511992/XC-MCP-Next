# XC-MCP-Next

炫彩 IDE 的原生 MCP 插件，让 MCP 客户端读取当前编辑状态、维护炫语言工程、查询模块与界面资料，并在后台编译、运行和验证程序。一个 `plug_xcmcp.dll` 提供 **92 个工具**：30 个 `xc_*` 实时 IDE 工具，以及 62 个 `xcide_*` 工作区工具。

**1.4.0 默认使用 C++，也可以[构建 Rust 候选版](#从源码构建与打包)。** 两个后端都在单个 DLL 内运行，不包含、释放或调用 Python。 工程和资源处理在 DLL 内执行；编译由 DLL 直接启动隔离 IDE 及其配套编译器；运行交互、调试输出和 PNG 截图通过 Win32/WIC 实现。使用发行 DLL 只需安装插件并配置 HTTP 连接。

仓库另外保留可选的 Python `xcbuild` 命令行和 `bridge` 兼容脚本。它们是独立入口，需要使用者自行运行；原生 DLL 的构建和运行不依赖这些脚本。

## 功能概览

| 能力 | 具体功能 |
| --- | --- |
| 实时 IDE 操作 | 查询活动工程、解析状态、编辑缓冲、函数和符号；打开、新建、导入文件；保存并发送编译菜单命令 |
| 输出与弹窗诊断 | 读取输出窗格；读取当前 IDE 的 Win32/XCGUI 提示框正文，返回截断、读取失败与超时信息 |
| 工程维护 | 从官方模板创建工程；切换现有配置和 x86/x64 平台；维护源码登记、断点、监视表达式和书签；检查磁盘工程 |
| 文本读写 | 读取和更新磁盘源码，保留支持的编码、BOM 和换行；支持 UTF-8、UTF-16 LE/BE、GB18030 |
| 模块管理 | 查询已安装模块、依赖和反向依赖；增删工程引用；通过实时工具生成模块头文件和源文件 |
| 开发资料查询 | 搜索本机代码片段、语言说明、控件、属性、事件和函数补全；查询示例、UI 模板及主题，复制素材到新目录 |
| 布局与资源 | 检查 XML 布局，查询节点、属性和资源；读取磁盘文件或 ZIP 中的布局与资源表 |
| ZIP 操作 | 列出成员、读取文本、导出单个成员，执行对应的大小、CRC、路径及覆盖检查 |
| 后台编译 | 私有桌面启动专属 IDE，读取真实诊断，核对编译完成、零错误、新 EXE 和目标架构 |
| 后台运行与交互测试 | 捕获调试输出、异常和退出码；执行窗口等待、点击、文本输入、按键、断言和 PNG 截图 |
| 私有 IDE 管理 | 创建长期使用的后台 IDE，查询工具与实例，定向调用并关闭；支持空闲自动关闭 |
| 会话与预览 | 按客户端隔离工程选择，查询选择历史、撤销/重做选择；生成本地工程或 EXE 的检查快照 |

## 选择合适的入口

| 入口 | 操作对象 | 窗口行为 | 依赖与结果 |
| --- | --- | --- | --- |
| `xc_*` MCP 工具 | 当前 HTTP 连接所属的 IDE | 使用该 IDE 所在桌面；不会自动移到后台 | 原生 DLL；`xc_build` 仅确认命令投递 |
| `xcide_*` MCP 工具 | 磁盘工程或本 DLL 创建的私有 IDE | 编译、运行和交互使用独立私有桌面 | 原生 DLL；`xcide_build` 核对诊断与新 PE 产物 |
| `xcbuild build` / `watch` | 指定磁盘工程和经核验的 IDE 实例 | 自启编译 IDE 使用独立私有桌面 | 可选 Python CLI + 已安装插件；解析 IDE 输出并返回编译结果 |
| `xcbuild run` | 指定工程的交互调试会话 | 当前桌面，成功后保留 IDE | 可选 Python CLI；保留实例 ID/PID/URL |

需要自动化后台编译时，可调用 `xcide_build` 或 `xcbuild build`。在已打开的前台 IDE 上调用 `xc_build`、`xc_menu_cmd`，仍是在该 IDE 中编译。

## 安装与连接

### 环境要求

- Windows x64 和兼容的炫彩 IDE；本机验收版本为 AMD64 ABI v3，其他 IDE 版本需要复验。
- 目标 IDE 及工程所需的模块、MSVC 和 Windows SDK。插件调用原生工具链，不自带炫语言编译器。
- 支持 Streamable HTTP 的 MCP 客户端。原生连接无需 Python、CLI 后端或 token。

### 安装插件

1. 保存工程并关闭要更新的 IDE。
2. 将发行包中的 `plug_xcmcp.dll` 复制到 `<IDE>/data/plug/plug_xcmcp.dll`；旧版本备份放在插件目录外。
3. 重启 IDE，在 Rust 版的「MCP 输出」标签或 C++ 版的输出窗格查找 MCP 地址，单实例通常为 `http://127.0.0.1:18766/mcp`。即使旧布局保存了多个「MCP 输出」，重启后也只显示一个，无需重置布局。
4. 在客户端添加下面的 HTTP 配置，地址替换为实际输出地址。
5. 调用 `tools/list` 和 `xc_status`，确认有 92 个工具、版本为 `1.4.0`、`workspaceBackend` 与安装版本一致（`native C++` 或 `native Rust`）。

```json
{
  "mcpServers": {
    "xc-ide": {
      "type": "http",
      "url": "http://127.0.0.1:18766/mcp"
    }
  }
}
```

同样的配置见 [mcp.json](mcp.json)。卸载时先关闭 IDE，再移走插件 DLL。

### 多实例与端口

每个 IDE 进程有独立的服务、端口和 `instanceId`。服务只监听 `127.0.0.1`；默认首选 18766，占用时由系统分配端口，不能假设第二个实例一定是 18767。

| 配置 | 含义 |
| --- | --- |
| 不设置 `XC_MCP_PORT` | 首选 18766，冲突时分配空闲端口 |
| `XC_MCP_PORT=0` | 由系统分配空闲端口 |
| `XC_MCP_PORT=<非零端口>` | 使用指定端口，冲突时报错 |
| `XC_MCP_INSTANCE_DIR` | 更改实例登记目录；默认 `%LOCALAPPDATA%/xc-mcp/instances` |
| HTTP `X-XC-Instance` 头 | 将请求限定到指定进程实例；IDE 重启后需更新 |
| HTTP `X-XC-Project` 头 | 限定工程路径，值为完整路径的 UTF-8 百分号编码；不匹配返回 409 |

从输出窗格或登记目录中的 JSON 获取实际地址，并通过 `GET /health` 核对 `instanceId`、PID、IDE 路径及当前工程。`.token` 文件为兼容字段，当前服务不进行 token 认证；Host、Origin 和目标身份检查仍生效。

客户端应重新连接重启后的 IDE，不能继续把旧实例 ID 当作新进程。可选的 Python 客户端中，`list` 只列出已响应的实例；`resolve` 不会把未完成的探测当成“只有一个匹配”。旧 stdio 客户端可使用 `bridge/stdio_bridge.py`；选择器、请求预算和出错后的处理见 [多实例接入](doc/MULTI_INSTANCE.md)。

## 工具清单

以下清单覆盖全部 92 个工具。参数的类型、必填项、枚举和范围以当前连接的 `tools/list` 返回的 `inputSchema` 为准。

### 实时 IDE 工具：30 个

| 功能 | 工具名称 | 说明 |
| --- | --- | --- |
| 状态与解析 | `xc_status`、`xc_get_project`、`xc_parse_status`、`xc_reset_parse_count` | 服务版本、当前工程、解析状态与计数 |
| 服务与日志 | `xc_server`、`xc_ide_log` | 查询/控制服务，向 IDE 面板写入日志 |
| 保存与编译 | `xc_save_all`、`xc_build`、`xc_menu_cmd` | 保存文件；投递编译、重新编译、编译全部命令 |
| 输出与提示框 | `xc_get_output`、`xc_get_dialogs` | 输出窗格与当前提示框分别读取；弹窗接口只读 |
| 编辑与文件读取 | `xc_editor_get`、`xc_editor_set`、`xc_read_file` | 读取实时缓冲或磁盘文本；`xc_editor_set` 写磁盘，按返回提示重新加载 |
| 创建与导入文件 | `xc_new_file`、`xc_add_file`、`xc_add_dir_files` | 创建模板文件、单文件导入和按扩展名批量导入 |
| 工程与项目树 | `xc_list_projects`、`xc_open_in_ide`、`xc_tree_probe` | 枚举工程、打开文件、查询/选择/清理项目树 |
| 符号与函数 | `xc_symbol`、`xc_goto_function`、`xc_list_functions` | 查询符号、定位函数及枚举函数 |
| 模块 | `xc_module_info`、`xc_module_list`、`xc_module_search`、`xc_module_add`、`xc_module_remove`、`xc_module_create` | 查询、引用管理与模块骨架生成 |
| 开发探测 | `xc_probe_cmd` | Rust 仅支持已确认的只读窗格查询，见[调用范围](doc/SINGLE_DLL.md#使用) |

批量导入目录需先存在于 IDE 项目树中。文件打开、新建、导入、保存和相关菜单操作在 IDE 主线程执行。编辑器缓冲与磁盘内容可能不同，修改磁盘或进行工作区编译前应保存需要保留的编辑。

### 工作区工具：62 个

| 功能 | 工具名称 | 说明 |
| --- | --- | --- |
| 后端状态 | `xcide_status` | 原生工作区后端与安装状态 |
| 工程基础 | `xcide_project_new`、`xcide_project_info`、`xcide_project_list`、`xcide_project_template_list`、`xcide_project_doctor`、`xcide_project_open` | 创建、查询、枚举、检查工程与选择会话工程 |
| 编译配置 | `xcide_project_config_list`、`xcide_project_config_set` | 查询或切换工程已有的配置、架构 |
| 源码登记 | `xcide_project_sources_list`、`xcide_project_sources_add`、`xcide_project_sources_remove` | 维护工程 XML 中的源码清单；移除登记不删除文件 |
| 断点 | `xcide_project_breakpoints_list`、`xcide_project_breakpoints_add`、`xcide_project_breakpoints_remove` | 维护磁盘工程中的断点元数据 |
| 监视与书签 | `xcide_project_debug_list`、`xcide_project_debug_watch_add`、`xcide_project_debug_watch_remove`、`xcide_project_debug_bookmark_add`、`xcide_project_debug_bookmark_remove` | 管理监视表达式和书签元数据 |
| 磁盘文本 | `xcide_editor_read`、`xcide_editor_write` | 按路径读写文本，保留支持的编码与换行 |
| 模块 | `xcide_module_list`、`xcide_module_search`、`xcide_module_dependencies`、`xcide_module_add`、`xcide_module_remove` | 模块查询、依赖分析和工程引用增删 |
| 原生参考资料 | `xcide_reference_sources`、`xcide_reference_search`、`xcide_reference_show` | 查询资料来源、搜索准确条目并读取内容 |
| 示例工程 | `xcide_example_list`、`xcide_example_info`、`xcide_example_copy` | 查询并派生本机示例到新目录 |
| 界面模板 | `xcide_ui_template_list`、`xcide_ui_template_info`、`xcide_ui_template_copy` | 查询与复制完整布局、皮肤素材 |
| 代码主题 | `xcide_theme_list`、`xcide_theme_info` | 读取字体、颜色与皮肤配置；不切换 IDE 主题 |
| 界面布局 | `xcide_interface_list`、`xcide_interface_check`、`xcide_interface_nodes`、`xcide_interface_node` | 列出、检查布局并查询节点 |
| 资源 | `xcide_resource_list`、`xcide_resource_show` | 资源分类、名称、属性和相对资产查询 |
| ZIP | `xcide_archive_list`、`xcide_archive_read`、`xcide_archive_export` | 成员清单、文本读取与单成员导出 |
| 后台编译 | `xcide_build` | 编译诊断与新 EXE、架构检查 |
| 后台运行 | `xcide_runtime_run`、`xcide_runtime_test` | 调试输出、异常、退出码及交互测试 |
| 预览快照 | `xcide_preview_recipes`、`xcide_preview_capture`、`xcide_preview_latest` | 本地工程/EXE 检查快照与缓存 |
| 工程选择会话 | `xcide_session_status`、`xcide_session_history`、`xcide_session_undo`、`xcide_session_redo` | 当前选择、历史及选择的撤销/重做 |
| 私有 IDE | `xcide_ide_tools`、`xcide_ide_start`、`xcide_ide_list`、`xcide_ide_call`、`xcide_ide_stop` | 发现可用实时工具，创建、查询、调用和关闭私有 IDE |

断点、监视和书签是工程文件元数据；这些接口不提供实时变量求值或源级单步调试。`xcide_session_undo/redo` 撤销/重做工程选择，不撤销源码编辑。预览快照也不等同于运行截图。

## 调用示例与结果判断

### 会话与共同参数

| 参数 | 用途 |
| --- | --- |
| `workspace_session` | 1–64 个英文字母、数字、下划线或连字符；不同客户端使用不同名称，并在后续请求持续携带 |
| `workspace_project` | 为本次调用显式指定 `.xcproj`；未指定时使用会话所选工程 |
| `workspace_ide` | 为本次调用指定兼容的 IDE 安装根目录 |
| `dry_run` | 按工具 schema 预览操作计划，不写工程或会话；不能作为实际执行成功的证明 |

省略会话名时使用共享 `default`。只有 `default` 在未选择时可临时使用宿主当前工程；即使查询成功，`xcide_session_status.project` 仍可为 `null`。例如，会话已选 A，查询 B 时传 `workspace_project` 不会让下一次相对路径写入转向 B。要改变选择，请成功执行 `xcide_project_open`（不切换前台窗口）、`xcide_project_new`、`xcide_example_copy`，或撤销/重做选择。选择跨客户端重连保留，宿主 IDE 退出后清空。

下列 `name`/`arguments` 对象是 MCP `tools/call` 的 `params`。例如完整请求为：

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/call",
  "params": {
    "name": "xcide_project_open",
    "arguments": {
      "project_file": "D:/work/Demo/Demo.xcproj",
      "workspace_session": "client_a"
    }
  }
}
```

### 编译现有工程

先保存需要编译的磁盘内容，再选择工程、检查依赖并编译：

```jsonl
{"name":"xcide_project_open","arguments":{"project_file":"D:/work/Demo/Demo.xcproj","workspace_session":"client_a"}}
{"name":"xcide_project_doctor","arguments":{"workspace_session":"client_a"}}
{"name":"xcide_build","arguments":{"workspace_session":"client_a","diagnostics":true,"timeout":90}}
```

工作区调用在宿主内串行执行。`xcide_build.timeout` 默认为 240 秒，允许 30–1200 秒；这是编译等待预算，客户端请求超时还应留出 IDE 启动、初始解析和清理时间。

成功需同时检查 MCP 外层没有 `isError:true`、正文 `ok:true`、`compiler.compiled:true`、`compiler.errorCount:0` 和有效的 `exe` 结果。`exe` 包含路径、架构、大小和 SHA-256；`diagnostics` 与 `compiler.output` 保留诊断及原始输出。失败、跳过编译或旧 EXE 不作为本次成功产物。

### 创建工程并查询模块

以下示例先查看计划，再创建新目录中的工程；配置名称应来自所选模板：

```jsonl
{"name":"xcide_project_new","arguments":{"directory":"D:/work","name":"Demo","platform":"x64","dry_run":true,"workspace_session":"client_a"}}
{"name":"xcide_project_new","arguments":{"directory":"D:/work","name":"Demo","platform":"x64","workspace_session":"client_a"}}
{"name":"xcide_project_open","arguments":{"project_file":"D:/work/Demo/Demo.xcproj","workspace_session":"client_a"}}
{"name":"xcide_module_search","arguments":{"query":"module_xcgui_class","workspace_session":"client_a"}}
```

从查询结果取得准确模块路径后，使用 `xcide_module_dependencies` 检查依赖，再通过 `xcide_module_add` 添加引用。示例、UI 模板和参考条目的 ID 同样应从对应 `list/search` 结果获取。

`xcide_editor_write` 的 `input_file` 是提供新内容的文本文件路径，不是内联文本；目标由 `path` 指定。按目标编码转换后的文件（含 BOM 和换行）不得超过 32 MiB，`dry_run:true` 也检查这个上限。磁盘写入不会更新未保存的编辑缓冲。

### 读取当前 IDE 的输出与弹窗

```jsonl
{"name":"xc_get_output","arguments":{"tailLines":100,"maxChars":16000}}
{"name":"xc_get_dialogs","arguments":{"maxChars":16000}}
```

`xc_get_output.ok` 只表示读取成功。`checkFailed:true` 表示当前完整窗格含代码检查或解析错误，即使 `truncated:true`、返回的末尾几行看不到错误也能识别。`checkFailed:false` 不代表编译完成。要确认磁盘工程能否编译，请用 `xcide_build`。

`xc_get_dialogs` 读取当前连接 IDE 的可见提示框，不自动确认或关闭。应同时检查弹窗结果的 `ok`、`complete`、`dialogs` 和 `errors`；`count:0` 不能单独证明读取成功。正文读取、辅助窗口过滤和版本限制见 [弹窗接口](doc/DIALOGS.md)。

### 后台运行与交互测试

已有 EXE 可直接运行并核对退出码：

```json
{"name":"xcide_runtime_run","arguments":{"exe":"D:/work/Demo/Debug64/Demo.exe","output":"D:/work/reports","timeout":30,"expected_exit_code":0}}
```

交互测试需要目标程序接入 [automation_bridge.h](examples/automation_counter/automation_bridge.h)，在窗口 UI 线程安装适配器；截图要求 GDI 绘制。完整工程用法见 [计数器示例](examples/automation_counter/README.md)，场景参考 [scenario.json](examples/automation_counter/scenario.json)。

```json
{"name":"xcide_runtime_test","arguments":{"exe":"D:/work/Counter/Debug64/Counter.exe","scenario":"D:/work/Counter/scenario.json","output":"D:/work/reports","timeout":40}}
```

场景支持 `wait_window`、`click`、`text`、`key`、`wait`、`assert_debug`、`assert_title`、`screenshot`、`close`、`wait_exit`。每次运行在报告根目录下建立唯一 `run-*` 子目录。断言、退出结果和截图共同用于验收；未接入适配器的任意程序不能直接使用这些交互接口。

### 管理长期使用的私有 IDE

```jsonl
{"name":"xcide_ide_start","arguments":{"workspace_project":"D:/work/Demo/Demo.xcproj","workspace_session":"client_a","idle_timeout":1800}}
{"name":"xcide_ide_list","arguments":{"workspace_session":"client_a"}}
```

将 `xcide_ide_start` 返回的 `directory` 作为 `xcide_ide_call` 和 `xcide_ide_stop` 的 `instance`；不是 `instanceId`、PID 或临时副本的 `ide_root`。`xcide_ide_call` 还需传入 `tool`；可选的 `args_json` 和 `args_file` 二选一，内容必须是 JSON 对象。`xcide_ide_tools` 返回可调用实时工具及 schema。

私有实例只接受本 DLL 创建且仍持有的会话目录；不接管其他宿主留下的实例。默认空闲 1800 秒后关闭，可通过 `idle_timeout` 调整。

## 后台编译的具体行为

`xcide_build` 会检查工程打开时和重新编译时的完整输出。只要本轮出现代码检查失败、解析错误或非零错误汇总，就返回 `ok:false`、`compiler.compiled:false`、`exe:null`。即使后面出现“编译完成”或“错误(0)”，也请按 `diagnostics` 中的文件、行列和消息修正代码。成功还需要核对新生成的 EXE 及其架构。

`xcide_build` 在临时目录准备专属 IDE 副本，链接所需安装资源并加载原生插件，在独立 Windows 桌面启动。IDE 即使主动显示主窗口或弹窗，也位于该私有桌面；插件不切换用户输入桌面，不发送全局键鼠输入。结束后关闭专属 IDE 并清理副本；宿主 IDE 继续提供服务。

可选的 `xcbuild build/watch` 直接使用所选安装目录中的 IDE，可按工程匹配并正常关闭已有目标，再在私有桌面启动新的编译进程。它不会复制整套安装；请先保存该目标 IDE 中的编辑。其他工程实例不作为清理目标。

CLI 通过 `CreateDesktopW` 创建唯一桌面，再用标准库 `ctypes` 调用 `CreateProcessW`，显式设置 `STARTUPINFO.lpDesktop`。只设置 `SW_HIDE` 无法保证后续窗口继续隐藏；Python 的 `subprocess.STARTUPINFO` 也不转发桌面字段。

CLI 的窗口归属核验及 `WM_CLOSE` 在所属桌面的工作线程执行，正常退出后释放进程和桌面句柄；`watch` 下一轮释放旧桌面再建立新桌面。创建/选择桌面失败会报错，关闭超时会保留诊断，不自动确认弹窗或强杀所选 IDE。

## 可选 xcbuild 命令行

需要本机 Python 3、已安装插件的炫彩 IDE，以及仓库中的 `xcbuild/`、`bridge/instances.py`。以下命令在仓库根目录执行，参数放在子命令后：

```powershell
$env:XC_IDE_ROOT = 'I:\xcide'
python -I -B xcbuild\xcbuild.py build --project 'D:\work\Demo\Demo.xcproj' --json -v
python -I -B xcbuild\xcbuild.py watch --project 'D:\work\Demo\Demo.xcproj' --interval 1.5
python -I -B xcbuild\xcbuild.py run --project 'D:\work\Demo\Demo.xcproj' --json
python -I -B xcbuild\xcbuild.py doctor --project 'D:\work\Demo\Demo.xcproj'
```

| 命令 | 行为 |
| --- | --- |
| `build` | 后台编译一次，读取结果并关闭自启 IDE；`--json` 输出结构化结果，`-v` 输出启动详情 |
| `watch` | 监视 `.xc/.xh/.xcs` 的磁盘变更，变更稳定后后台重编译；启动时不主动编译，Ctrl+C 退出并清理 |
| `run` | 在当前桌面发送 `compile_all`，成功后保留 IDE 供交互使用；其编译结果不证明被调试 EXE 已启动 |
| `doctor` | 只读检查安装、实例和工程环境；用 `tools/list` 按名称核对五个编译所需工具，缺项时列出名称，不以 29 或 92 等总数判定兼容 |

各命令支持 `--project/-p`、`--instance`、`--url`、`--instance-dir`。`build/run` 的 `--json` 将结果写到 stdout，中文日志写到 stderr，均为 UTF-8。返回码 `0` 为成功，`1` 表示编译未获完整成功证据或 `doctor` 有未通过项，`2` 表示参数或执行异常（如无法确认身份或安全关闭）。自动化同时保留两路输出和退出码。

完整参数、进程生命周期、返回字段、默认超时与排错说明见 [xcbuild/README.md](xcbuild/README.md)。

## 使用边界与排错

| 现象或限制 | 说明与处理 |
| --- | --- |
| 编译时 IDE 仍在前台 | 确认入口：`xc_build/xc_menu_cmd` 操作当前 IDE，`xcbuild run` 也保留当前桌面；后台编译使用 `xcide_build` 或已更新的 `xcbuild build/watch` |
| 工具只有 29/30 个或后端不是原生 | 检查实际连接的 PID/端口、插件版本和部署路径；更新后重启目标 IDE 并重连 |
| 多实例选择不唯一或收到 409 | 指定正确工程与实例，检查请求头/选择器；重启后使用新 ID，不自动改连邻近实例 |
| 磁盘改动未出现在 IDE | 实时缓冲与磁盘独立；先保存需保留的编辑，再按工具返回提示重新加载 |
| `ok:true` 但程序未验证 | `xc_build` 只确认投递，`xc_get_dialogs.ok` 只代表读取成功；编译、运行、交互各自检查对应结果 |
| 工作区编译目标不是 EXE | 当前 `xcide_build` 的产物验收要求 EXE，并核验 x86/x64；未解析的输出路径变量会被拒绝 |
| 运行截图不可用 | 检查目标已安装测试适配器并使用 GDI；不支持 D2D 截图或任意第三方控件的通用操作 |
| ZIP/XML 输入受限 | 支持普通单卷 ZIP 的 stored/DEFLATE；上限 64 MiB、10000 成员、8 MiB 单成员，不支持 ZIP64/加密/链接/危险重复路径；XML 禁止 DTD 和外部实体 |
| 修改或请求超时 | 先回读实际状态与诊断，再决定后续操作；后台任务部分完成不能直接当作未执行 |

工程写入使用原子替换、冲突检查和跨实例写锁。宿主退出时回收其 Job 中仍运行的子进程；私有实例记录和用户指定的报告目录可能保留用于排查。详细边界见 [工作区工具说明](doc/WORKSPACE.md) 与 [单 DLL 使用说明](doc/SINGLE_DLL.md)。

## 从源码构建与打包

默认后端是 C++。Windows x64 上运行以下命令，会使用 IDE 配套的 MSVC 14.41.34120 / Windows SDK 10.0.19041.0 编译，并审计 AMD64 DLL 的导入项和插件导出：

```powershell
pwsh -File dll/build.ps1 -Backend Cpp -IdeRoot I:/xcide
pwsh -File dll/verify-native.ps1 -Backend Cpp -Dll out/native-dll/plug_xcmcp.dll
```

可用 `XC_MCP_BACKEND=cpp` 或 `rust` 指定构建、验收和打包后端，显式命令参数优先。Rust 默认开启 `log-pane`，启动时会选中「MCP 输出」一次，后续请求不会切换标签。启动地址也会记录在 DLL 同目录的 `xc_mcp_next.log`。它使用锁定的离线依赖、Rust 1.75.0 和 `x86_64-pc-windows-msvc`，执行默认 release 构建，不启用验收 feature：

```powershell
pwsh -File dll/build.ps1 -Backend Rust -IdeRoot I:/xcide
pwsh -File dll/verify-native.ps1 -Backend Rust -Dll out/rust-dll/plug_xcmcp.dll
```

两个后端都包含 92 个工具 schema，构建会检查仅有原来的四个插件导出。Rust 是显式选择的候选构建；构建不会替换已安装插件或改变默认的 C++ 发行路径。

```text
out/
  native-dll/                              # 默认 C++ DLL
  native-dll.build/                        # C++ 中间文件及 JSON 报告
  rust-dll/                                 # 显式 Rust DLL
  rust-dll.build/                           # Rust Cargo target 及 JSON 报告
  single-dll/                               # C++ 安装包目录
  rust-single-dll/                          # Rust 安装包目录
  xc-mcp-next-single-dll-win-x64.zip        # C++ 包
  xc-mcp-next-single-dll-rust-win-x64.zip   # Rust 包
```

`-IdeRoot` 必须指向已有安装目录；路径可用引号包裹。`-OutputDirectory` 可指定独立 DLL 目录，对应报告和中间产物放在同级的 `<目录名>.build/`。`-CompileOnly` 仅适用于 C++。

开发验收使用 Python 测试驱动和隔离 IDE；它们不参与 DLL 的构建或运行：

```powershell
python -I -B -X utf8 test/test_single_dll_functional.py --backend Cpp --dll out/native-dll/plug_xcmcp.dll
pwsh -File dll/package.ps1 -Backend Cpp -FunctionalReport out/functional/<本次运行>/report.json

# Rust 版在私有桌面上验证，第二条命令通过后打包
python -X utf8 -B test/test_single_dll_functional.py --backend Rust
python -X utf8 -B dll/verify.py --backend Rust --functional-report out/functional/<Rust 实测运行>/report.json
```

Rust 打包使用 `-Backend Rust` 和与 Rust DLL 匹配的完整实测报告；脚本会核对报告中的 DLL 完整性、92 项目录、每项工具至少一次成功的非 dry-run 调用及构建后端。构建和打包路径彼此独立，Rust 包写入 `out/rust-single-dll/` 和 `out/xc-mcp-next-single-dll-rust-win-x64.zip`。ZIP 包含 DLL、构建/二进制审计、安装说明、HTTP 配置和 `verification/` 中的调用记录及截图。

## 验证记录

**2026-12-14 Rust x64** 在隔离的炫彩 IDE 中通过 18 个场景，199 次调用覆盖 92 个工具。实测「MCP 输出」自动选中并刷新请求记录。每个工具至少有一次成功的非预演调用。`xc_probe_cmd` 验证只读窗格查询，未执行旧版命令 20、21。`xc_reset_parse_count` 在空闲副本中完成零值写入和回读。详见 [Rust 实测范围](doc/rust-migration/IMPLEMENTATION_STATUS.md)。

**2026-11-29 C++ 源码验证**：最终构建的 DLL 通过原生二进制审计；隔离 IDE 中 **92/92 工具通过，18 个场景、190 次调用，零错误、零失败、零跳过**。同一 DLL 的 `xcbuild` 后台实机专项 4/4 通过；1,298 次桌面采样未发现前台占用或输入桌面窗口泄漏。另有 95 项离线/测试宿主回归通过，3 项可选实机用例跳过。完整哈希、证据及范围见 [本次验证记录](doc/FUNCTIONAL_VERIFICATION.md#2026-11-29-源码回归) 和 [本次 JSON 摘要](doc/verification/source-regressions-20261129.json)；复验入口见 [原生工作区验证](doc/WORKSPACE.md#定向回归) 和 [CLI 验证说明](xcbuild/README.md#验证范围)。本次只提交源码、测试和文档，不发布新的 DLL 或 ZIP。

下表是**截至 2026-11-28 的历史实测**，不是对后续源码的复验。

| 验证对象 | 已完成结果 | 覆盖内容 |
| --- | --- | --- |
| 1.4.0 原生 DLL | 92/92 工具，18 场景、189 次调用 | 工程、编码、ZIP、资源、实时 IDE、后台编译、运行交互、截图及正常退出 |
| 弹窗专项 | 13 项通过 | Win32/XCGUI 中文正文、辅助窗口过滤、实例/桌面隔离、超时恢复 |
| 传输专项 | 15 项通过 | 连接、参数、并发、Host/Origin 与日志边界 |
| 发行验收 | 7 项通过 | 包内 DLL 与报告哈希、原生二进制和发行内容 |
| xcbuild 后台修复 | 54 项离线回归、4 项实机测试通过 | 创建/启动/选择桌面失败、关闭超时、CLI JSON、编译错误、启动超时后关闭、连续编译 |

后台修复实机测试于 2026-11-28 完成：1,301 次桌面采样未发现本次 IDE 出现在当前桌面或占据前台，测试启动的 IDE 均退出。测试还直接核对私有桌面名称、主窗口 PID 归属和新 x64 PE；50 毫秒采样不代表穷举每个瞬间。证据写入 `out/xcbuild-background/<运行时间>/`，复验命令见 [CLI 验证说明](xcbuild/README.md#验证范围)。

两次验证的范围见 [验证记录](doc/FUNCTIONAL_VERIFICATION.md)；[发行版 JSON 摘要](doc/verification/native-1.4.0.json) 仅对应 11 月 28 日的 DLL。结果覆盖主要功能和重点异常路径，不代表全部参数组合或所有 IDE 版本均已验证。

## 目录与详细文档

| 路径 | 内容 |
| --- | --- |
| `src/` | 原生 MCP/HTTP、IDE 接口、工作区与进程实现 |
| `dll/` | C++ 构建、二进制审计、打包脚本和 HTTP 配置示例 |
| `xcbuild/` | 可选命令行编译、监视与实例生命周期管理 |
| `bridge/` | 可选实例发现、旧 stdio 客户端兼容与开发脚本 |
| `examples/automation_counter/` | 原生交互测试适配器、计数器源码及场景 |
| `test/` | 离线回归与隔离实机验收 |
| `out/` | 本地构建、安装包与测试证据；生成文件不提交源码仓库 |

- [安装、升级与原生 DLL 生命周期](doc/SINGLE_DLL.md)
- [工作区参数、文件格式和隔离边界](doc/WORKSPACE.md)
- [CLI 功能、参数、结果和排错](xcbuild/README.md)
- [多实例发现与 HTTP/stdio 协议](doc/MULTI_INSTANCE.md)
- [提示框读取格式与诊断](doc/DIALOGS.md)
- [原生交互测试示例](examples/automation_counter/README.md)
- [IDE ABI](doc/abi.md)
