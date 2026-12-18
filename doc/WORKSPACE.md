# 原生 DLL 工作区工具

1.4.0 的 62 个 `xcide_*` 工具直接由 C++ DLL 实现，与 30 个 `xc_*` 工具共用一个 Streamable HTTP 地址。安装方法见 [SINGLE_DLL.md](SINGLE_DLL.md)。当前发行路径不使用 MCPB、Python 运行环境或 CLI 后台进程。

| 工具前缀 | 功能 |
| --- | --- |
| `xcide_project_*` | 模板创建、打开/枚举工程、编译配置、源码登记、断点/监视/书签和检查 |
| `xcide_editor_*` | 磁盘文本读写，保留 UTF-8/UTF-16/GB18030 编码与换行 |
| `xcide_module_*` | 已安装模块清单、查询、依赖分析与工程引用增删 |
| `xcide_reference_*` | 代码片段、语言、控件、属性、事件及补全参考 |
| `xcide_example_*` / `xcide_ui_template_*` / `xcide_theme_*` | 示例、界面模板、主题查询与素材复制 |
| `xcide_interface_*` / `xcide_resource_*` | XML 布局、节点与资源查询、布局检查 |
| `xcide_archive_*` | ZIP 清单、文本读取及单成员导出；CRC、大小和路径校验 |
| `xcide_build` | 私有桌面 IDE 编译、诊断与新 PE 产物检查 |
| `xcide_runtime_*` | 私有桌面运行、调试日志、交互断言、原生 PNG 截图 |
| `xcide_preview_*` | 本地工程/产物检查快照、缓存与最新记录 |
| `xcide_ide_*` | 创建、查询、调用和停止本 DLL 拥有的私有 IDE |
| `xcide_session_*` | 当前选择、历史与工程选择撤销/重做 |

## 工程选择与路径

原生 DLL 通过 `workspace_session` 区分会话，省略时为共享的 `default`。非会话工具依次使用：本次显式工程（`workspace_project`，或该工具支持的 `project_file` / `target_project`）、会话已选工程、宿主当前工程（仅 `default`）。同时传入多个工程路径时，必须指向同一工程；`workspace_ide` 是**本次**使用的安装目录，不是工程目录。

- 要固定后续调用的工程，请执行 `xcide_project_open`；`xcide_project_new` 和 `xcide_example_copy` 成功后选择新工程。普通读写、检查、编译和 `dry_run` 不改变选择。默认会话借用宿主工程也不写入历史：工具的 `project_file` 可以有值，而 `xcide_session_status.project` 为 `null`。
- `xcide_session_status` / `xcide_session_history` 直接返回已有选择，即使工程已移走或安装目录不可用也可查询。`xcide_session_undo` / `xcide_session_redo` 忽略临时工程/安装路径，只检查要到达的 `.xcproj`；目标缺失或 XML 无效时报错，当前选择与历史游标不变。`dry_run` 验证目标但不移动游标。
- `xcide_editor_read/write` 的相对 `path` 以本次工程目录为基准；无工程时以 IDE 目录为基准。目标不在工程或该 IDE 目录内时需显式传 `allow_outside_project:true`。`xcide_editor_write.input_file` 是内容来源，单独解析；同一段文本转成目标编码（含 BOM、换行）后不得超过 **32 MiB**，预演也检查。真正写入后才回读并返回 `verified:true`。
- 写回 `.xcproj` 前，对序列化字节检查 32 MiB 上限并重新解析 XML，再在跨实例写锁内比对原文件并原子替换。创建工程以及有变更的断点、监视、书签操作，在 `dry_run` 也校验序列化结果。XML 禁止 DTD/外部实体；冲突时先重读工程，不要覆盖外部修改。

## 布局、模块与 ZIP 诊断

`xcide_interface_list/check` 递归扫描工程目录；`include_generated:true` 可包含生成目录。磁盘和 UI ZIP 中的 `main.xml`（文件名不区分大小写）及 `布局文件` 目录下的 XML 必须能解析为原生布局；其他 XML 按原生布局标记识别，支持带 BOM 的 UTF-16。普通清单 XML 不是布局。扫描只自动检查名为 `UI_ZIP.zip` 的归档，不区分文件名大小写。

| 字段/诊断 | 含义与处理 |
| --- | --- |
| `layouts` / `layoutCount` | 磁盘布局列表和数量，不含包内布局 |
| `uiZipCount` / `validUiZipCount` / `uiArchives` | 发现/验证通过的 UI 包数及逐包结果；`layoutMembers`、`resourceMembers` 分别列出识别出的布局与 `resource.res`；先检查该包的 `valid` |
| `ui-zip` | 归档或成员未通过校验；看 `diagnostics[].file`、`message` 和可用的 `member` 定位。扫描也检查非 XML 文件的解压大小和 CRC |
| `ui-zip-budget` | 每个 UI 包另有 **64 MiB 累计解压验证预算**；超出时 `ok:false`、该包 `valid:false`、诊断 `integrity_failure:false`。表示未完成验证，不代表归档已损坏 |
| `missing-module` / `ambiguous-module` | `xcide_project_doctor` 额外按文件名（不区分大小写）比对 `data/XC-Module`、`data/XC-Module-dev` 的已安装模块；无匹配为错误，多个匹配为警告。枚举出错为 `module-catalog-unavailable` |

`xcide_project_doctor` 同时检查源码登记（缺失或越出工程目录为 `missing-source`），汇总布局、UI 包和模块诊断。检查返回的 `errorCount` 只计错误，不计警告；阅读 `diagnostics`，不要只看工具调用是否返回正文。

手动处理其他 ZIP 时用 `xcide_archive_list/read/export`：支持普通单卷 ZIP 的 stored/DEFLATE，最多 10000 个成员、64 MiB 归档、8 MiB 单成员，不支持 ZIP64。`list` 的 `readable` / `problems` 来自目录项，`crc_verified:false` 不是校验失败。读取或导出指定成员时才实际校验大小和 CRC；加密、链接、重复/危险路径或不支持的压缩方式均不可读。导出需提供**尚不存在、且不在 IDE 安装内**的 `output`。

## 进程、超时与清理

- `xcide_build` 在新开的私有 IDE 中检查启动和重编译输出。启动检查失败就直接返回诊断，不再投递重编译。后续清屏或零错误汇总不能抵消本轮错误。查看 `diagnostics` 定位问题，`compiler.output` 保留原文，解析出的 `message` 不含行尾 CRLF。成功还要核对零错误汇总、新 EXE 和目标架构；单有“编译完成”或 `xc_build` 投递成功都不够。
- `xcide_runtime_run/test` 的 `timeout` 默认为 30 秒，范围 0.1–1200 秒。它是子进程启动后的总等待预算。交互步骤通常默认 5 秒，可在场景里指定 `0 < timeout <= 120`；等待窗口和适配器握手共享同一步预算，不为握手再计一次时间。`wait` 若不设步骤超时，则按 `seconds` 等待，仍受总截止时间限制。
- 调试文本 `debug_output` 最多保留 4 MiB UTF-8。运行中超限、交互超时或断言失败，返回 `ok:false`；仍在运行的本次子进程树由 Job 回收。已经建立报告时，在 `output/run-*/report.json` 核对 `error`、`steps`、`terminated`、`exit_code`；参数无效或进程未成功启动不保证有报告。
- `xcide_ide_start.directory` 必须是新目录；返回 `directory` 是后续 `instance` 参数。默认 `idle_timeout` 为 1800 秒（10–86400）。`xcide_ide_list` 默认只列本宿主在默认根目录下持有的实例；启动时用了自定义目录，列举时传对应的 `root`。
- 显式 `xcide_ide_stop` 只向私有桌面上 PID 核实的目标窗口投递关闭，即使私有 HTTP 已停也尝试正常关闭；窗口不能安全确认或关闭超时则报错。空闲回收和宿主退出可终止**自己 Job 中**的进程，不接管旧实例。已退出的子进程按 `stopped` 报告，不应单凭这个值推断退出原因；会话记录与运行报告可能保留。[安装与生命周期](SINGLE_DLL.md) 说明临时副本的清理边界。

工作区调用在宿主中串行执行。客户端请求超时应留出排队、启动及清理时间；超时不等于操作已回滚。元数据操作验证磁盘状态，不能代替 IDE 实时调试器。修改磁盘前先保存要保留的编辑缓冲。原生预览包不兼容旧 CLI 的预览缓存。

## 定向回归

在 Windows 仓库根目录设置 `XC_IDE_ROOT` 指向含配套 MSVC/SDK 的安装目录，然后运行：

```powershell
python -I -B -X utf8 test/test_native_workspace_regressions.py
python -I -B -X utf8 test/test_native_process_regressions.py
```

前者使用临时工程检查会话、编码、ZIP、模块及相对安装路径；后者编译 Win32 测试宿主，检查关闭/空闲回收、调试输出上限、交互超时和插件初始化/退出别名。两者均不启动已安装的真实 IDE；不替代匹配本次构建 DLL 的实机验收。
