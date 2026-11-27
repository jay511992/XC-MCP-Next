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

所有工作区调用支持 `workspace_session`；省略时为共享的 `default`。显式 `workspace_project` 或工程参数可指定本次项目，`workspace_ide` 可指定本次参考的 IDE 安装目录。独立客户端应使用独立会话名。

接口参数沿用原工作区工具名称和 schema；结构化返回以当前版本为准。预览包由原生实现生成，不兼容旧 CLI 的预览缓存。私有 IDE 仅接受当前 DLL 创建并仍持有的实例目录，不接管其他进程或之前宿主的实例。

ZIP 支持普通单卷 ZIP 的 stored/DEFLATE，最多 10000 个成员、64 MiB 归档、8 MiB 单成员。拒绝加密、符号链接、重复/危险名称和不支持的压缩方式；不支持 ZIP64。XML 禁止 DTD/外部实体。工程写入使用原子替换、冲突检查与跨实例写锁。

工作区调用在宿主中串行执行；编译和运行时客户端需设置足够的请求超时。元数据操作验证磁盘状态，不能代替 IDE 实时调试器。修改磁盘前应保存 IDE 中的编辑缓冲。
