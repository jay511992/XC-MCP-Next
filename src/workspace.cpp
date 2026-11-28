#include "workspace.hpp"
#include "instance.hpp"
#include "workspace_catalog.hpp"
#include "workspace_internal.hpp"
#include <atomic>
#include <cmath>
#include <regex>

namespace workspace {
namespace {
std::recursive_mutex mutex;
std::map<std::string, Session> sessions;
std::atomic<bool> closing{false};
void validate(const J &value, const J &schema, const std::string &key) {
    auto type = str(schema, "type");
    require(type.empty() || (type == "string" && value.isStr()) || (type == "object" && value.isObj()) ||
                (type == "array" && value.isArr()) || (type == "boolean" && value.type() == js::BOOL) ||
                ((type == "number" || type == "integer") && value.type() == js::NUM),
            "Invalid argument type: " + key);
    if (type == "integer")
        require(std::floor(value.asNum()) == value.asNum(), "Expected integer: " + key);
    if (schema.has("minimum"))
        require(value.asNum() >= get(schema, "minimum").asNum(), "Argument below minimum: " + key);
    if (schema.has("maximum"))
        require(value.asNum() <= get(schema, "maximum").asNum(), "Argument above maximum: " + key);
    if (schema.has("enum")) {
        bool found = false;
        for (auto &item : get(schema, "enum").items())
            if (item.dump() == value.dump())
                found = true;
        require(found, "Invalid enum argument: " + key);
    }
    if (type == "array")
        for (auto &item : value.items())
            validate(item, get(schema, "items"), key + "[]");
    if (type == "object") {
        auto &props = get(schema, "properties");
        for (auto &item : get(schema, "required").items())
            require(value.has(item.asStr()), "Missing required argument: " + item.asStr());
        for (auto &item : value.fields()) {
            require(props.has(item.first) || flag(schema, "additionalProperties", true),
                    "Unknown argument: " + item.first);
            if (props.has(item.first))
                validate(item.second, get(props, item.first), item.first);
        }
    }
}
} // namespace
J list() {
    static const J catalog = [] {
        J result = array();
        for (auto item : kWorkspaceCatalog)
            result.push(parseJson(item));
        return result;
    }();
    return catalog;
}
std::string call(const std::string &name, const J &args, bool &isError) {
    std::lock_guard<std::recursive_mutex> guard(mutex);
    isError = false;
    try {
        require(!closing, "IDE is closing");
        J schema;
        auto catalog = list();
        for (auto &tool : catalog.items())
            if (str(tool, "name") == name) {
                schema = get(tool, "inputSchema");
                break;
            }
        require(schema.isObj(), "Unknown workspace tool: " + name);
        validate(args, schema, "arguments");
        J values = args;
        for (auto &p : get(schema, "properties").fields())
            if (!values.has(p.first) && p.second.has("default"))
                values.set(p.first, get(p.second, "default"));
        auto sessionName = str(values, "workspace_session", "default");
        require(std::regex_match(sessionName, std::regex("[A-Za-z0-9_-]{1,64}")),
                "Invalid workspace_session");
        Session &session = sessions[sessionName];
        Context ctx{values, session};
        ctx.dry = flag(values, "dry_run");
        auto op = name.substr(6);
        bool sessionOp = op.rfind("session_", 0) == 0;
        if (!sessionOp) {
            ctx.ide = values.has("workspace_ide") ? workspace::resolved(path(str(values, "workspace_ide")))
                                                  : hostRoot();
            require(fs::is_regular_file(ctx.ide / L"炫彩IDE.exe"),
                    "IDE installation does not contain 炫彩IDE.exe");
            for (auto key : {"workspace_project", "project_file", "target_project"})
                if (values.has(key)) {
                    auto candidate = workspace::resolved(path(str(values, key)));
                    require(ctx.project.empty() || samePath(ctx.project, candidate),
                            "Conflicting project arguments");
                    ctx.project = candidate;
                }
            if (ctx.project.empty())
                ctx.project = session.project;
            if (ctx.project.empty() && sessionName == "default") {
                auto current = instance::currentProjectFile();
                if (!current.empty())
                    ctx.project = path(current);
            }
            if (!ctx.project.empty()) {
                Project check(ctx.project);
            }
        }
        J result;
        if (op == "status") {
            result = object();
            result.set("backend", std::string("native C++"));
            result.set("application", std::string("xcide"));
            result.set("ide_root", pathText(ctx.ide));
            result.set("workspace_tools", 62);
        } else if (sessionOp) {
            result = object();
            if (op == "session_undo" || op == "session_redo") {
                bool undo = op == "session_undo";
                if (undo)
                    require(session.cursor > 1, "No earlier project selection");
                else
                    require(session.cursor < session.history.size(), "No later project selection");
                auto next = undo ? session.cursor - 1 : session.cursor + 1;
                Project target(session.history[next - 1]);
                if (!ctx.dry) {
                    session.project = target.file;
                    session.cursor = next;
                }
            }
            result.set("project", session.project.empty() ? J() : J(pathText(session.project)));
            result.set("cursor", (int)session.cursor);
            if (op == "session_history") {
                J entries = array();
                size_t start = session.history.size() > size_t(number(values, "limit", 20))
                                   ? session.history.size() - number(values, "limit", 20)
                                   : 0;
                for (size_t i = start; i < session.history.size(); ++i) {
                    J entry = object();
                    entry.set("project", pathText(session.history[i]));
                    entry.set("current", i + 1 == session.cursor);
                    entries.push(entry);
                }
                result.set("entries", entries);
            }
        } else if (op.rfind("project_", 0) == 0 || op.rfind("editor_", 0) == 0)
            result = projectTool(op, ctx);
        else if (op.rfind("module_", 0) == 0 || op.rfind("reference_", 0) == 0 ||
                 op.rfind("theme_", 0) == 0 || op.rfind("example_", 0) == 0 ||
                 op.rfind("ui_template_", 0) == 0)
            result = libraryTool(op, ctx);
        else if (op.rfind("interface_", 0) == 0 || op.rfind("resource_", 0) == 0 ||
                 op.rfind("archive_", 0) == 0)
            result = assetTool(op, ctx);
        else
            result = processTool(op, ctx);
        require(result.isObj(), "Native tool returned invalid result");
        if (!result.has("ok"))
            result.set("ok", true);
        if (ctx.dry)
            result.set("dry_run", true);
        isError = !flag(result, "ok", true);
        return result.dump();
    } catch (const std::exception &e) {
        isError = true;
        J r = object();
        r.set("ok", false);
        r.set("error", std::string(e.what()));
        return r.dump();
    }
}
void shutdown() {
    closing = true;
    stopProcesses();
}
} // namespace workspace
