# 原生交互测试示例

这三个源码文件来自 cli-anything-xcide 的测试适配器和计数器示例，保留 Apache-2.0 许可证。`automation_bridge.h` 是 C++，无需 CLI 或 Python 运行环境。

创建 x64 调试工程，添加 `module_xcgui_class.h` 及依赖，将 main.xc 和 automation_bridge.h 放入工程，使用 `xcide_build` 编译。然后调用：

```json
{"name":"xcide_runtime_test","arguments":{"exe":"D:/work/Counter/Debug64/Counter.exe","scenario":"D:/work/scenario.json","output":"D:/work/reports","timeout":40}}
```

把 scenario.json 复制到所指定位置。测试会校验窗口标题、输入中文、点击计数按钮并生成两张 PNG。目标程序需使用 GDI 绘制；适配器只有在专用环境变量、随机 token 和私有桌面同时匹配时启用。协议环境变量沿用 `CLI_ANYTHING_XCIDE_TEST_*` 名称以兼容已有测试程序。
