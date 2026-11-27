# XC-MCP-Next

炫彩 IDE 的原生 C++ MCP 插件。一个 `plug_xcmcp.dll` 提供 **92 个工具**：30 个 `xc_*` 实时 IDE 工具，以及 62 个 `xcide_*` 工作区工具。

**1.4.0 全部在 C++ 中实现，不包含、释放或调用 Python。** 工程和资源处理在 DLL 内执行；编译由 DLL 直接启动隔离 IDE 及其配套编译器；运行交互、调试输出和 PNG 截图通过 Win32/WIC 实现。构建和打包使用 PowerShell 与 MSVC，无解释器载荷。

## 安装与连接

1. 保存工程并关闭目标 IDE。
2. 将发行包中的 `plug_xcmcp.dll` 复制到 `<IDE>/data/plug/plug_xcmcp.dll`。
3. 重启 IDE，等待输出窗格显示 MCP 地址，通常为 `http://127.0.0.1:18766/mcp`。
4. 在客户端添加 Streamable HTTP 连接。多实例以输出窗格或 `%LOCALAPPDATA%/xc-mcp/instances/*.json` 中的实际地址为准。
5. `tools/list` 应有 92 个工具，`xc_status` 应返回版本 `1.4.0` 和 `workspaceBackend: native C++`。

[mcp.json](mcp.json) 提供 HTTP 配置示例。无需 token；Host、Origin、实例 ID 与工程选择保护保持生效。

- [安装、使用及限制](doc/SINGLE_DLL.md)
- [工作区工具](doc/WORKSPACE.md)
- [当前验证记录](doc/FUNCTIONAL_VERIFICATION.md)
- [弹窗接口](doc/DIALOGS.md)
- [多实例协议](doc/MULTI_INSTANCE.md)
- [IDE ABI](doc/abi.md)

## 使用

`xc_*` 操作当前连接的 IDE，包括未保存的编辑缓冲、保存、编译命令、输出与弹窗。`xcide_*` 读取磁盘工程、维护配置和源码、查询模块/参考资料/模板/主题、检查布局与资源、读取 ZIP、隔离编译、运行测试及管理私有 IDE。

每个客户端使用独立的 `workspace_session`，并在后续请求中持续携带同一名称：

```jsonl
{"name":"xcide_project_open","arguments":{"project_file":"D:/work/Demo/Demo.xcproj","workspace_session":"client_a"}}
{"name":"xcide_project_sources_list","arguments":{"workspace_session":"client_a"}}
{"name":"xcide_build","arguments":{"workspace_session":"client_a","diagnostics":true,"timeout":90}}
```

`xc_build` 返回命令投递结果；`xcide_build` 验证编译结束、错误数和新 EXE。具名会话跨客户端重连保留，随宿主 IDE 退出清空。参数、范围及 `dry_run` 支持以工具 schema 为准。

## 从源码构建

需要 Windows x64、兼容的炫彩 IDE、MSVC 2022 和 Windows SDK。当前脚本使用 IDE 配套的 MSVC 14.41.34120 / SDK 10.0.19041.0。

```powershell
pwsh -File dll/build.ps1 -IdeRoot I:/xcide
pwsh -File dll/verify-native.ps1 -Dll out/native-dll/plug_xcmcp.dll
```

也可运行 `build.bat`，输出为 `out/plug_xcmcp.dll`，同样包含全部 92 个工具。`dll/build.ps1` 默认输出到 `out/native-dll`。

测试驱动使用开发机 Python 和参考 CLI 创建测试夹具；它们不参与 DLL 构建、发行或运行。原有 `bridge/` 脚本保留用于开发测试与旧客户端兼容，默认连接直接访问 DLL 的 HTTP 服务。

```powershell
python -I -B -X utf8 test/test_single_dll_functional.py --dll out/native-dll/plug_xcmcp.dll
pwsh -File dll/package.ps1 -FunctionalReport out/functional/<本次运行>/report.json
```

打包要求对应 DLL 哈希的 92 工具通过报告，输出 `out/xc-mcp-next-single-dll-win-x64.zip`，其中附请求/响应与交互截图。构建和测试不会替换用户正在使用的 IDE 插件。
