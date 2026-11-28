"""Expose the trusted local cli-anything-xcide installation as a separate stdio MCP."""

import json
import os
from pathlib import Path
import shutil
import sys
import tempfile

import click


SELECT_PROJECT = {"xcide_project_open": "project.open-selected", "xcide_project_new": "project.new",
                  "xcide_example_copy": "example.copy"}
NAVIGATE = {"xcide_session_undo", "xcide_session_redo"}


def load_backend():
    checkout = os.environ.get("XCIDE_CLI_ROOT")
    if checkout:
        source = Path(checkout).expanduser().resolve() / "xcide" / "agent-harness"
        if not (source / "cli_anything/xcide/xcide_cli.py").is_file():
            raise ValueError(f"XCIDE_CLI_ROOT 下未找到 xcide/agent-harness：{checkout}")
        sys.path.insert(0, str(source))
    from cli_anything.xcide import xcide_cli
    return xcide_cli


def parameter_schema(param):
    kind = param.type
    if param.nargs != 1:
        raise ValueError(f"不支持的 CLI 参数形状：{param.name} (nargs={param.nargs})")
    if isinstance(kind, click.Choice):
        schema = {"type": "string", "enum": list(kind.choices)}
    elif isinstance(kind, (click.IntRange, click.FloatRange)):
        schema = {"type": "integer" if isinstance(kind, click.IntRange) else "number"}
        if kind.min is not None:
            schema["exclusiveMinimum" if kind.min_open else "minimum"] = kind.min
        if kind.max is not None:
            schema["exclusiveMaximum" if kind.max_open else "maximum"] = kind.max
    elif isinstance(kind, click.types.BoolParamType):
        schema = {"type": "boolean"}
    elif isinstance(kind, (click.Path, click.types.StringParamType)):
        schema = {"type": "string"}
    else:
        raise ValueError(f"不支持的 CLI 参数类型：{param.name} ({kind.name})")
    if param.multiple:
        schema = {"type": "array", "items": schema}
    if getattr(param, "help", None):
        schema["description"] = param.help
    if type(param.default) in (str, int, float, bool):
        schema["default"] = param.default
    return schema


def leaves(group, parents=()):
    for name, command in group.commands.items():
        if command.hidden or (not parents and name == "repl"):
            continue
        levels = (*parents, (name, command))
        if isinstance(command, click.Group):
            yield from leaves(command, levels)
        else:
            yield levels


class WorkspaceTool:
    def __init__(self, levels):
        from mcp.types import Tool

        self.levels = levels
        name = "xcide_" + "_".join(part.replace("-", "_") for part, _ in levels)
        properties = {
            "workspace_project": {"type": "string", "description": "本次操作的 .xcproj；省略时使用本连接的工程选择。"},
            "workspace_ide": {"type": "string", "description": "本次使用的 IDE 安装根目录。"},
            "dry_run": {"type": "boolean", "description": "传递 CLI --dry-run：不写工程或会话；只读查询或操作计划由命令决定。"},
        }
        required = []
        for _, command in levels:
            for param in command.params:
                if param.name in properties:
                    raise ValueError(f"{name} 的 CLI 参数重名：{param.name}")
                properties[param.name] = parameter_schema(param)
                if param.required:
                    required.append(param.name)
        if name in ("xcide_ide_call", "xcide_ide_stop"):
            required.append("instance")
        self.spec = Tool(name=name, description=levels[-1][1].help or " ".join(part for part, _ in levels),
                         inputSchema={"type": "object", "properties": properties,
                                      "required": required, "additionalProperties": False})

    def argv(self, arguments, session_file):
        from cli_anything.xcide.core.session import Session

        values = dict(arguments)
        argv = ["--json", "--session-file", str(session_file)]
        if values.pop("dry_run", False):
            argv.append("--dry-run")
        navigate = self.spec.name in NAVIGATE
        ide = values.pop("workspace_ide", None)
        if ide and not navigate:
            argv.extend(("--ide", str(Path(ide).expanduser().resolve())))
        selected = Session(session_file).project
        project = values.pop("workspace_project", None)
        if navigate:
            project = None
        elif not project and not selected and not any(key in values for key in ("project_file", "target_project")):
            project = os.environ.get("XCIDE_CLI_PROJECT")
        if project:
            project = Path(project).expanduser().resolve()
            argv.extend(("--project", str(project)))
        for key in ("target_project", "project_file"):
            if key in values:
                target = Path(values[key]).expanduser().resolve()
                if project and project != target:
                    raise ValueError(f"{key} 与 workspace_project 指向不同工程。")
                values[key] = str(target)
                project = target
        if not project:
            project = selected
        cwd = Path(project).parent if project else None
        if self.levels[0][0] == "session":
            cwd = None
        for part, command in self.levels:
            argv.append(part)
            positionals = []
            for param in command.params:
                if param.name not in values:
                    continue
                value = values[param.name]
                if isinstance(param.type, click.IntRange):
                    value = int(value)
                if isinstance(param, click.Argument):
                    positionals.append(str(value))
                elif param.is_flag:
                    if value:
                        argv.append(param.opts[0])
                else:
                    items = value if param.multiple else [value]
                    argv.extend(f"{param.opts[0]}={item}" for item in items)
            if positionals:
                argv.extend(["--", *positionals])
        return argv, cwd


def cli_result(completed):
    stdout, stderr = (stream.decode("utf-8", errors="replace").strip()
                      for stream in (completed.stdout, completed.stderr))
    for stream, other, other_key in ((stdout, stderr, "cli_stderr"), (stderr, stdout, "cli_stdout")):
        try:
            payload = json.loads(stream)
        except ValueError:
            continue
        if isinstance(payload, dict):
            if other:
                payload[other_key] = other
            if completed.returncode:
                payload["cli_exit_code"] = completed.returncode
            return payload, completed.returncode != 0 or payload.get("ok") is False
    return {"ok": False, "error": "CLI 没有返回 JSON 对象。", "cli_exit_code": completed.returncode,
            "cli_stdout": stdout, "cli_stderr": stderr}, True


async def workspace_call(tool, arguments, session_file, worker, env):
    import anyio
    from cli_anything.xcide.core.session import Session

    name = tool.spec.name
    with tempfile.TemporaryDirectory(dir=session_file.parent) as directory:
        staged = Path(directory) / "session.json"
        if session_file.exists():
            shutil.copyfile(session_file, staged)
        argv, cwd = tool.argv(arguments, staged)
        if name in NAVIGATE:
            env = env.copy()
            env.pop("XC_IDE_ROOT", None)
        with anyio.fail_after(1800):
            completed = await anyio.run_process(worker, input=json.dumps(argv).encode(), cwd=cwd,
                                                env=env, check=False)
        payload, failed = cli_result(completed)
        if payload.get("session_file") == str(staged):
            payload["session_file"] = str(session_file)
        if failed or arguments.get("dry_run"):
            return payload, failed
        if payload.get("session_saved") is False and (name in SELECT_PROJECT or name in NAVIGATE):
            payload.update(ok=False, error="CLI 操作已完成但会话保存失败；连接选择未变，请先回读，不要重试操作。")
            return payload, True
        try:
            if name in NAVIGATE:
                staged.replace(session_file)
            elif name in SELECT_PROJECT:
                selected = payload.get("project_file")
                if not selected or not Path(selected).is_absolute():
                    raise ValueError("CLI 未返回明确的工程路径")
                connection = Session(session_file)
                connection.select(project=selected, action=SELECT_PROJECT[name])
                if connection.modified:
                    connection.save()
        except (OSError, RuntimeError, ValueError) as exc:
            payload.update(ok=False, error=f"CLI 操作已完成，但未能保存连接的工程选择：{exc}；请先回读，不要重试操作。")
            return payload, True
        return payload, False


async def serve(backend, session_file, with_ide=False):
    import anyio
    from mcp.server.lowlevel import Server
    from mcp.server.stdio import stdio_server
    from mcp.types import CallToolResult, TextContent

    live = None
    instructions = "xcide_* 操作磁盘工程或私有 IDE，不读取当前编辑器的未保存内容。"
    if with_ide:
        import http.client

        sys.path.insert(0, str(Path(__file__).resolve().parent))
        from live_tools import LiveTools, instances

        try:
            live = await anyio.to_thread.run_sync(LiveTools)
            instructions += f" xc_* 固定绑定到 IDE 实例 {live.target.instance_id}。"
        except (instances.InstanceError, OSError, ValueError, http.client.HTTPException) as exc:
            instructions += f" 未连接实时 IDE：{exc}。选定实例后重新连接即可；工作区工具仍可用。"
            print(instructions, file=sys.stderr, flush=True)
    server = Server("xcide-workspace-cli", version=backend.__version__, instructions=instructions)
    catalog = {}
    for levels in leaves(backend.cli):
        tool = WorkspaceTool(levels)
        if tool.spec.name in catalog:
            raise ValueError(f"重复的工具名：{tool.spec.name}")
        catalog[tool.spec.name] = tool
    lock = anyio.Lock()
    worker = [sys.executable, "-I", "-X", "utf8", "-B", str(Path(__file__).resolve()), "--cli"]
    worker_env = os.environ.copy()
    for key in ("XCIDE_CLI_ROOT", "XC_IDE_ROOT"):
        if worker_env.get(key):
            worker_env[key] = str(Path(worker_env[key]).expanduser().resolve())

    @server.list_tools()
    async def list_tools():
        return [tool.spec for tool in catalog.values()] + (list(live.tools.values()) if live else [])

    @server.call_tool()
    async def call_tool(name, arguments):
        if live and name in live.tools:
            return await anyio.to_thread.run_sync(live.call, name, arguments)
        if name not in catalog:
            raise ValueError(f"未知工作区工具：{name}")
        async with lock:
            try:
                payload, failed = await workspace_call(catalog[name], arguments, session_file, worker, worker_env)
            except TimeoutError:
                payload, failed = {"ok": False, "error": "CLI 超时，操作可能已部分完成；先回读，不要盲目重试。"}, True
            except (OSError, ValueError) as exc:
                payload, failed = {"ok": False, "error": str(exc)}, True
        return CallToolResult(content=[TextContent(type="text", text=json.dumps(payload, ensure_ascii=False))], isError=failed)

    async with stdio_server() as (reader, writer):
        await server.run(reader, writer, server.create_initialization_options())


def main():
    if sys.argv[1:] == ["--cli"]:
        load_backend().cli.main(args=json.load(sys.stdin.buffer), prog_name="cli-anything-xcide")
        return
    import argparse
    import anyio

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--with-ide", action="store_true", help="Also expose tools from one verified, already running IDE plugin.")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="xc-mcp-workspace-") as directory:
        anyio.run(serve, load_backend(), Path(directory) / "session.json", options.with_ide)


if __name__ == "__main__":
    try:
        main()
    except (ImportError, ValueError) as exc:
        sys.exit(f"xcide-workspace: {exc}（请检查 XCIDE_CLI_ROOT、CLI 及 bridge/requirements-workspace.txt 依赖）")
