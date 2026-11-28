# 1.4.0 原生 DLL 验证记录

## 2026-11-29 源码回归

本次实机验收使用**模块文件名大小写修复后的最终构建**。本机 DLL 为 `out/github-sync-20261129/final-dll/plug_xcmcp.dll`，1,480,704 字节，SHA-256：`69d53304cd94dd866619d5f4eefc5023d3a85a296de2263ae133f003b30e8307`。`verify-native.ps1` 审计通过，未发现解释器标记或内嵌运行时资源。

| 实机验收 | 结果与边界 |
| --- | --- |
| 原生 DLL 全功能 | `test_single_dll_functional.py` 在隔离 IDE 副本验证 **92/92 工具、18 个场景、190 次调用**；0 错误、0 失败、0 跳过。完成于 2026-11-29 00:40:56（UTC+08:00） |
| `xcbuild` 私有桌面编译 | `test_xcbuild_background.py` **4/4 通过**：CLI JSON 编译、错误诊断、启动超时清理、连续编译。四份报告的插件哈希均与最终 DLL 相同。按 50 毫秒间隔共采样 1,298 次，前台占用、输入桌面窗口泄漏和观察器错误均为 0；采样不等于持续无间断观测 |

仓库提供[本次验证摘要（JSON）](verification/source-regressions-20261129.json)。原始审计见本机 `out/github-sync-20261129/final-audit.log`，全功能实测见 `out/github-sync-20261129/final-functional/report.json`，后台编译报告在 `out/xcbuild-background/20261129-003932-563615de/`。原始 `out/` 证据不提交，本次不发布 DLL 或安装包。

另有 **95 项离线/测试宿主回归通过，3 项跳过**，与上述两组实机结果分别计数：

| 测试脚本 | 实际结果 | 验证对象 |
| --- | --- | --- |
| `test/test_instances.py` | 57 通过 | 定向发现、健康探测、进程和窗口归属、`doctor` 按名称检查工具 |
| `test/test_bridge_regressions.py` | 12 通过 | `build/run` 的输出基线与投递确认；旧成功重现不算新结果，新完成行可复用零错汇总；stdio 转发预算 |
| `test/test_workspace_cli_mcp.py` | 7 通过、3 跳过 | 可选 CLI 桥的会话选择与参数路由；未启用该脚本的三个实机用例 |
| `test/test_native_workspace_regressions.py` | 10 通过 | 原生测试宿主中的会话、XML、ZIP、编码、模块文件名大小写/歧义和相对安装路径 |
| `test/test_native_process_regressions.py` | 9 通过 | Win32 测试宿主中的运行预算、调试输出上限、私有进程回收和插件启动/退出 |

## 2026-11-28 发行 DLL 历史验收

Windows x64 / 炫彩 IDE AMD64 ABI v3。此历史报告对应下列 SHA-256 的 C++ 原生 DLL，不沿用 1.3.0 内嵌 Python 版本的结论，也不证明后续源码已通过相同验收。

- 全功能：**92/92 工具，18 个场景、189 次调用，零失败、零跳过**。
- 弹窗专项：13 项通过，覆盖 Win32/XCGUI 正文、辅助窗口过滤、桌面/实例隔离及超时恢复。
- 传输专项：15 项通过，覆盖连接、参数、并发客户端、Host/Origin 及日志边界。
- 发行验收：7 项通过，并重新生成安装 ZIP；DLL 与全功能报告哈希一致。
- 二进制：AMD64 PE，1,457,152 字节；无资源载荷，无 Python 导入或解释器入口/脚本路径标记。
- 运行审计：每 50 ms 采样宿主 IDE 的子进程，持有进程句柄避免 PID 复用混淆；本次只观察到 IDE、编译工具、控制台宿主和测试 EXE，无 Python。采样不保证捕获所有极短生命周期进程。

DLL SHA-256：`c644fe1d7b1ba6ce2736ed5cb4590cf46c9d02c207027ca25aa7d9d20f86ab69`

仓库内保留 [验证摘要](verification/native-1.4.0.json)，包含全部通过工具名、二进制导入、子进程种类及 ZIP 哈希。

当时的本机证据目录为 `out/functional/20261128-003046/`，内有 `实测报告.md`、`report.json`、`native-process-audit.json`。对应发行 ZIP 的 `verification/` 收录报告、调用记录和交互截图。源码仓库提供验证摘要，不提交本机 `out/`、EXE 或 DLL。

覆盖工程/会话隔离、配置与源码登记、断点/监视/书签元数据、模块依赖、参考库、示例/模板/主题、布局/资源/ZIP、文本读写、私有 IDE、预览及全部实时工具。ZIP 测试使用独立生成的 stored/fixed/dynamic DEFLATE 数据，另外验证 CRC 损坏、截断、危险名称、重复名称和拒绝覆盖；文本测试验证 UTF-8 BOM、UTF-16 LE/BE 与 GB18030 回写，XML 拒绝 DTD/外部实体。

编译检查新 EXE、架构和零错误输出；故意破坏源码后要求返回第二行编译错误且不把旧 EXE 当作成功产物。保存测试实际修改编辑缓冲、保存到磁盘并恢复。运行测试核对计数状态、中文输入、两张非空 PNG、退出码和无强制终止。私有 IDE 与宿主均检查正常退出。

开发测试驱动使用 Python 和参考 CLI 建立隔离夹具；被测 IDE 的 PATH 仅含 System32，Python/CLI 环境变量指向无效路径。DLL、原生构建脚本、HTTP 连接与发行包均不依赖 Python。

验证覆盖各工具主要功能与重点失败路径，不穷举所有参数组合。元数据断点功能不代表实时调试器；预览读取本地状态，运行截图需要测试适配器和 GDI 模式。其他 IDE 版本仍需针对其 ABI 复验。
