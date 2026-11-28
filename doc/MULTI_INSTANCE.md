# 多 IDE 实例 MCP

本功能是**多个 IDE 进程分别服务不同工程/客户端**，不是让一个 IDE 同时拥有多个活动工程。1.4.0 原生 DLL 提供 30 个 `xc_*` 实时工具（包括只读的 [`xc_get_dialogs`](DIALOGS.md)）和 62 个 `xcide_*` 工作区工具，合计 92 个。HTTP 实例选择与[工作区工程选择](WORKSPACE.md#工程选择与路径)是两件事。

## 1. 实例与端口

- 每个 IDE 进程有独立的 HTTP 服务，只绑定 `127.0.0.1`。
- 未设置 `XC_MCP_PORT`：首选 `18766`；被占用时由操作系统分配空闲端口，**不是固定顺延到 18767**。
- `XC_MCP_PORT=0`：直接由操作系统分配端口。
- 显式指定非零 `XC_MCP_PORT`：端口冲突则启动失败，不悄悄换端口。
- `instanceId` 由 PID 和进程创建时间组成。同一进程内稳定，IDE 重启后变化，避免 PID 复用造成误认。
- `xc_status` / `xc_server status` 提供实际 `port`、`pid`、`instanceId`；启动横幅也显示实际地址和 ID。

每个实例在 `%LOCALAPPDATA%\xc-mcp\instances` 发布 `<instanceId>.json` 和 `<instanceId>.token`。**MCP 已取消 token 认证**；`.token` 仅为旧客户端兼容保留，服务器不校验。可通过 `XC_MCP_INSTANCE_DIR` 把登记目录改到指定位置；IDE 与客户端必须使用同一个目录。

登记文件只是发现入口，客户端用 `GET /health` 核验 ID、PID、创建时间、exe 和地址，并取得**实时工程信息**。崩溃残留、损坏或身份不符的记录不算存活实例，不根据文件名猜测目标。

## 2. 发现与明确选择

在本项目目录执行（PowerShell）：

```powershell
python -I -B bridge\instances.py list --json
python -I -B bridge\instances.py resolve --project 'C:\work\项目A\项目A.xcproj' --json
python -I -B bridge\instances.py resolve --instance '<从 list 取得的 ID>' --json
```

输出含 `instanceId`、`pid`、`startedAt`、`url`、`port`、`ideExe`、`hwnd`、`projectFile`、`projectDir`、`projectName`、`tokenFile`。`tokenFile` 是兼容字段，连接不需要它。`hwnd` 是经过进程归属核验的 **Win32 HWND**，不是 XCGUI 的内部 HWINDOW。

选择规则：

| 情况 | 行为 |
| --- | --- |
| 没有选择器，恰好一个存活实例 | 自动绑定该实例，保留单实例便捷用法 |
| 没有选择器，零个或多个存活实例 | 明确报错，不默认连接 18766 或列表第一项 |
| `--project` | 按完整 Windows 工程路径匹配；规范化分隔符、大小写和 `.`/`..`，不按文件名模糊匹配 |
| 同一个工程在多个 IDE 中打开 | 报匹配不唯一，追加 `--instance` |
| `--instance` | 绑定该 IDE 进程；不指定工程时跟随该进程当前活动工程 |
| 同时指定项目、ID、URL | 条件必须全部一致，不能静默忽略其中一项 |
| 目标退出/重启，或按工程绑定后切换工程 | 原绑定报错；不重新发现并换到别的实例 |

参数优先于同名环境变量；不同选择器之间仍需交叉验证。不要只清空一个选择器却忘记环境里的另一个。

**列表不是排他证明。** `list` 尽力列出当时通过健康检查的实例。按登记选择的 `resolve` 则要确认唯一性：记录已明确拒绝连接，或核实身份/工程不符，可以排除；有效候选超时、持续返回 401、健康信息无法验证，或登记目录无法读取时，报 `DiscoveryIncompleteError`，不会把部分结果当“唯一匹配”或“未找到”。带工程的探测遇到 409 时会在保留实例身份的前提下复核实时工程，不用登记文件的旧 `projectFile` 作结论。可等待后重试只读发现，或用已知 `--instance` / `--url` 缩小范围。

## 3. stdio 接入（多实例推荐）

每个客户端独立启动自己的桥接进程，不共享同一对 stdin/stdout。桥接会发现地址和实例身份；连接不要求 token，无需配置任何凭据。

以下两个工程路径是示例，替换为实际 `.xcproj` 完整路径：

```json
{
  "mcpServers": {
    "xc-ide-A": {
      "type": "stdio",
      "command": "python",
      "args": [
        "I:\\xcide\\xc-plugin\\XC-MCP-Next\\bridge\\stdio_bridge.py",
        "--project", "C:\\work\\项目A\\项目A.xcproj"
      ]
    },
    "xc-ide-B": {
      "type": "stdio",
      "command": "python",
      "args": [
        "I:\\xcide\\xc-plugin\\XC-MCP-Next\\bridge\\stdio_bridge.py",
        "--project", "C:\\work\\项目B\\项目B.xcproj"
      ]
    }
  }
}
```

也可将 `--project` 换成 `--instance`，或两者同时指定。不带选择器的 stdio 桥要求唯一的存活实例；仓库 [mcp.json](../mcp.json) 则是固定 URL 的 **HTTP** 示例，不会执行发现。

桥接在第一次请求时绑定；之后不自动更换实例。IDE 重启后，即使仍打开同一个工程，也需要在客户端重新建立 MCP 连接/重启桥接进程。这是防误操作设计。旧端点若仍返回 401，桥接兼容性地在原目标重读一次 token；新服务器不要求 token。409 或断线不会转发到另一 IDE。

`stdio_bridge.py` 到插件的 HTTP 响应预算至少 120 秒。对非 `dry_run` 的下列原生调用，按 `arguments.timeout`（单位秒；省略时取默认）另留启动、排队或清理时间：

| 工具 | 工具默认 `timeout` | 桥接额外预留 |
| --- | ---: | ---: |
| `xcide_build` | 240 | 300 |
| `xcide_runtime_run` / `xcide_runtime_test` | 30 | 分别为 60 / 150 |
| `xcide_ide_start` / `xcide_ide_call` | 分别为 120 / 15 | 分别为 60 / 30 |

串行批次把这些调用的预算相加，再取与 120 秒的较大值。例如单次默认编译等待 540 秒；批次内另有一次 `timeout:1200` 的编译则共 2040 秒。外层客户端需自行配置请求超时。转发超时表示**操作状态未知**，桥不会重投；应先回读同一目标的输出、产物或报告。

### 另一个 stdio 入口：工作区 CLI 适配器

`bridge/workspace_cli_mcp.py` 运行已安装的 `cli-anything-xcide`，不是 HTTP 转发器，也不是原生 DLL 的后端。它按**一个 stdio 连接一份临时会话**隔离，不使用 DLL 的 `workspace_session`。每个 CLI 工作进程使用会话文件的临时副本；查询、编译或本次 `workspace_project` 覆盖不会替换连接的选择。仅成功的 `xcide_project_open/new`、`xcide_example_copy` 提交选中的工程，`xcide_session_undo/redo` 提交历史移动，`dry_run` 不提交。`XCIDE_CLI_PROJECT` 仅在没有已选工程也没有本次显式工程时用作默认值。

`--with-ide` 可额外绑定一个已运行的实时 IDE；找不到合适实例时仍可用工作区工具。在临时副本中运行不等于磁盘事务：CLI 已完成文件操作但会话保存失败时，或 CLI 超时（1800 秒）时，桥报告错误；先回读工程、产物和 `xcide_session_status`，不要直接重做创建或复制。

## 4. HTTP 直连

先执行 `list` 或 `resolve`，将各自的 `url` 配置给客户端；token 不需要配置。以下端口和 ID 均为示意，不能假设自动分配的第二个端口是 18767：

```json
{
  "mcpServers": {
    "xc-ide-A": {
      "type": "http",
      "url": "http://127.0.0.1:18766/mcp",
      "headers": {
        "X-XC-Instance": "<A 的 instanceId>"
      }
    },
    "xc-ide-B": {
      "type": "http",
      "url": "http://127.0.0.1:18767/mcp",
      "headers": {
        "X-XC-Instance": "<B 的 instanceId>"
      }
    }
  }
}
```

如需把 HTTP 连接限制在一个工程，还应发送 `X-XC-Project`，其值为完整工程路径的 UTF-8 百分号编码：

```powershell
python -c "import urllib.parse; print(urllib.parse.quote(r'C:\work\项目A\项目A.xcproj', safe=''))"
```

将输出作为 `X-XC-Project` 头值。服务器执行前校验，工具响应前再次校验，健康信息也按快照校验；不匹配返回 409。仅填写 URL 的旧 HTTP 配置仍可用，但不会自动获得项目保护，建议带上身份/工程头或改用 stdio。

传输仍是无会话的 JSON HTTP MCP，协议版本 `2024-11-05`：`POST /mcp` 返回 JSON，通知返回 202 空正文；不提供 GET SSE 推送流，`GET /mcp` 返回 405。`GET /health` 返回无需 token 的实时实例元数据；Host/Origin 和可选目标头仍生效。

## 5. 等待与定向编译

```powershell
python -I -B wait_ready.py 40 --project 'C:\work\项目A\项目A.xcproj'
python -I -B wait_ready.py 40 --instance '<A_ID>'
$env:XC_IDE_ROOT = 'I:\xcide'
python -I -B xcbuild\xcbuild.py build --project 'C:\work\项目A\项目A.xcproj' --instance '<A_ID>' --json
```

- `wait_ready` 只有目标实例/工程匹配才成功；其他实例在线不算目标就绪。返回码 0=就绪、1=等待超时、2=配置/歧义/身份错误。
- `wait_ready 0` 表示只做一轮验证（最多 2 秒），不轮询；正数表示整次等待的总预算（默认 40 秒）。正数等待时每次健康探测最多 3 秒并受剩余总预算限制，允许在 Windows 明确报告旧端口拒绝连接后继续检查其他候选。
- `xcbuild` 找到唯一匹配工程时，仅正常关闭该目标。找不到工程实例且未指定 ID/URL 时，可创建自己管理的新 IDE。
- 显式 ID/URL 无匹配或选择不唯一时拒绝，不擅自创建替代实例。
- 关闭前核对持有进程句柄的 PID、创建时间、exe 和 HWND 归属，并再次核对当前工程；只发送目标窗口的 `WM_CLOSE`。出现保存对话框/超时则停止，不强杀。
- 新进程使用 `XC_MCP_PORT=0`，就绪必须对应新启动的确切 PID/创建时间/工程，不看别的端口是否返回 200。
- `build` 完成后清理自己启动的编译 IDE；`watch` 复用受控会话并在退出时清理；`run` 成功后有意保留调试 IDE，并报告其 ID/PID/URL；`doctor` 只读，不启动或结束 IDE。
- `XC_IDE_ROOT` 必须对应要管理的安装目录，不能用 A 的安装配置关闭 B 安装的进程。

编译仍通过 IDE 的原生翻译器和 F7 完成，没有改造编译器或修补 IDE exe。一个进程生命周期内重复 F7 的“跳过编译”限制仍存在，所以 xcbuild 需要定向重启。

## 6. 环境变量与安全边界

| 变量 | 使用方 / 含义 |
| --- | --- |
| `XC_MCP_PORT` | IDE 插件：默认首选 18766；0=自动分配；非零=固定端口 |
| `XC_MCP_INSTANCE_DIR` | IDE 与所有 Python 客户端：共同的登记目录 |
| `XC_MCP_PROJECT` | 客户端：工程完整路径选择器 |
| `XC_MCP_INSTANCE` | 客户端：实例 ID 选择器 |
| `XC_MCP_URL` | 客户端：显式本机 HTTP 地址；继续支持无登记的旧服务 |
| `XC_MCP_TOKEN` | 兼容字段，服务器不校验；可省略 |
| `XC_IDE_ROOT` | xcbuild：安装目录，含 `炫彩IDE.exe` |

MCP 服务**不需要 token**。兼容工具仍会读取 `XC_MCP_TOKEN`、所选实例 `tokenFile` 或旧 `%LOCALAPPDATA%\xc-mcp\token` 并发送 `X-XC-Token`，但当前服务器忽略这些头，不会因此返回 401。旧客户端无需修改即可继续连接；新客户端可完全省略 token。

非法 Host 或任何 Origin 头返回 403；目标实例/工程不匹配返回 409。Python 客户端只连接字面量回环地址，不走系统代理，不跟随重定向。旧服务若没有可验证身份，显式 URL 仍可做旧式调用，但 xcbuild 拒绝管理其进程。

这不是多用户权限隔离或文件系统沙箱，也**不再有身份认证**：任何能访问本机回环端口的同机进程都可调用 MCP；原工具的路径白名单和显式 `allowOutsideProject` 行为不变。所有待管理 IDE 都应升级插件，未升级实例不参与新登记发现。不要将端口暴露到局域网/公网，也不要在工作过程中手动切换正在编译的目标工程。

## 7. 测试与复现

```powershell
$env:PI_SCRATCH_DIR = Join-Path $PWD 'Temp\tests'
New-Item -ItemType Directory -Force -Path $env:PI_SCRATCH_DIR | Out-Null
python -I -B test\test_opt2.py --offline
python -I -B test\test_instances.py
python -I -B test\test_bridge_regressions.py
python -I -B test\test_native_transport.py
```

分别覆盖旧离线回归、Python 发现/绑定/进程管理、编译结果与桥转发预算、原生 HTTP/MCP 加测试 ABI。原生传输测试自行编译测试宿主，不会启动或关闭真实 IDE。另可运行 `python -I -B test/test_workspace_cli_mcp.py` 验证 CLI 会话隔离；需先安装 [工作区桥依赖](../bridge/requirements-workspace.txt) 和兼容的 `cli-anything-xcide`，实机用例仅在显式启用时运行。

真实双 IDE 验收使用 `test/test_multi_ide_live.py`，必须显式提供隔离 fixture。目录应在项目 Temp 或会话 scratch，包含 `.xcmcp-test` 标记和 `fixture.json`；A/B 工程都必须位于该 fixture 根之下：

```json
{
  "root": "<隔离测试根的绝对路径>",
  "ideA": "<测试 IDE A 安装目录>",
  "ideB": "<测试 IDE B 安装目录>",
  "instanceDir": "<隔离测试根>\\instances",
  "projects": {
    "A": "<隔离测试根>\\project-A\\A.xcproj",
    "B": "<隔离测试根>\\project-B\\B.xcproj"
  }
}
```

将示意路径替换为真实路径。两个 IDE 以相同 `XC_MCP_INSTANCE_DIR` 启动并分别打开两个最小控制台工程；各工程 `main.xc` 采用 UTF-8-BOM/CRLF，含 `// MCP_ISOLATED_A` 或 `// MCP_ISOLATED_B` 标记。示例主体可仅为 `函数 整型 入口函数()` 后缩进 `返回 0`，选择本机可用的 MSVC/SDK。

```powershell
python -I -B test\test_multi_ide_live.py --fixture '<测试根>\fixture.json' --baseline '<升级前 tools/list 数组文件>' --build
```

`--build` 明确允许定向重启、编译隔离工程 A。该脚本向 A 的测试源码添加注释，检查 B 不变，执行 HTTP/stdio 各两客户端、每客户端 50 次查询、无 token/错误 token 放行、目标头校验、等待隔离与编译清理；报告写入 fixture 内的 `verification-live.json`。不提供 `--build` 时不重启/编译，但仍执行隔离测试文件写入。

历史双实例实测和当时未执行的项目见 [验收记录](MULTI_INSTANCE_VERIFICATION.md)。不要直接运行带业务工程硬编码路径或批量 `taskkill /IM` 的历史脚本。
