#include "workspace_internal.hpp"
#include <algorithm>
#include <functional>
#include <regex>
#include <set>
#include <sstream>

namespace workspace {
namespace {
std::string generic(const fs::path &p) {
    return utf8(p.generic_wstring());
}
std::string trim(std::string s) {
    auto a = s.find_first_not_of(" \t\r\n"), b = s.find_last_not_of(" \t\r\n");
    return a == std::string::npos ? "" : s.substr(a, b - a + 1);
}
J exact(const J &items, const std::string &id, const std::string &key = "id") {
    J result;
    int count = 0;
    for (auto &i : items.items())
        if (lower(str(i, key)) == lower(id)) {
            result = i;
            ++count;
        }
    require(count == 1, "Identifier must exist uniquely: " + id);
    return result;
}
J fileInventory(const fs::path &root) {
    J result = array();
    for (auto &p : files(root)) {
        J i = object();
        i.set("file", generic(p.lexically_relative(root)));
        i.set("bytes", J((double)fs::file_size(p)));
        result.push(i);
    }
    return result;
}
} // namespace
J moduleCatalog(const fs::path &ide, bool namesOnly) {
    J items = array();
    for (auto library : {L"XC-Module", L"XC-Module-dev"}) {
        auto root = ide / L"data" / library;
        if (!fs::is_directory(root))
            continue;
        for (auto &p : files(root)) {
            auto filename = pathText(p.filename()), ext = lower(pathText(p.extension()));
            if (lower(filename).rfind("module_", 0) != 0 || (ext != ".h" && ext != ".xc"))
                continue;
            J item = object(), deps = array();
            item.set("file", filename);
            if (namesOnly) {
                items.push(item);
                continue;
            }
            item.set("path", pathText(p));
            item.set("name", filename);
            item.set("library", utf8(library));
            item.set("relative_path", generic(p.lexically_relative(ide)));
            auto content = decode(read(p)).text;
            std::istringstream lines(content);
            std::string line;
            int n = 0;
            while (n++ < 320 && std::getline(lines, line)) {
                line = trim(line);
                if (line.find("//@模块信息结束") != std::string::npos)
                    break;
                for (auto pair :
                     {std::make_pair("//@模块名称", "name"), std::make_pair("//@版本", "version"),
                      std::make_pair("//@作者", "author"), std::make_pair("//@模块备注", "remark")})
                    if (line.rfind(pair.first, 0) == 0)
                        item.set(pair.second, trim(line.substr(strlen(pair.first))));
                if (line.rfind("//@依赖", 0) == 0) {
                    auto names = line.substr(strlen("//@依赖"));
                    std::regex split("[,;\\s\"]+");
                    std::sregex_token_iterator it(names.begin(), names.end(), split, -1), end;
                    for (; it != end; ++it)
                        if (!it->str().empty() && it->str() != "无")
                            deps.push(J(it->str()));
                }
            }
            item.set("deps", deps);
            items.push(item);
        }
    }
    return items;
}
namespace {
J modulePlan(const J &catalog, const std::string &name) {
    validName(name);
    require(lower(name).rfind("module_", 0) == 0, "Expected module_*.h or module_*.xc filename");
    J ordered = array(), order = array(), diagnostics = array(), external = array(), cycles = array();
    std::set<std::string> visited, active;
    bool ok = true;
    std::function<void(const J &)> visit = [&](const J &item) {
        auto key = lower(str(item, "file"));
        if (visited.count(key))
            return;
        if (active.count(key)) {
            J cycle = array();
            cycle.push(J(str(item, "file")));
            cycles.push(cycle);
            return;
        }
        active.insert(key);
        for (auto &dep : get(item, "deps").items()) {
            auto depName = pathText(path(dep.asStr()).filename());
            if (lower(depName).rfind("module_", 0) == 0) {
                try {
                    visit(exact(catalog, depName, "file"));
                } catch (const std::exception &e) {
                    ok = false;
                    J d = object();
                    d.set("severity", std::string("error"));
                    d.set("message", std::string(e.what()));
                    diagnostics.push(d);
                }
            } else {
                J d = object();
                d.set("module", str(item, "file"));
                d.set("dependency", dep.asStr());
                external.push(d);
            }
        }
        active.erase(key);
        visited.insert(key);
        ordered.push(item);
        order.push(J(str(item, "file")));
    };
    visit(exact(catalog, name, "file"));
    J r = object();
    r.set("ok", ok);
    r.set("root", name);
    r.set("modules", ordered);
    r.set("order", order);
    r.set("module_count", (int)ordered.items().size());
    r.set("diagnostics", diagnostics);
    r.set("cycles", cycles);
    r.set("externalDependencies", external);
    return r;
}
const std::map<std::string, std::string> references = {{"snippets", "codeSnippet.json"},
                                                       {"language", "help.json"},
                                                       {"controls", "sys/objectName.config"},
                                                       {"properties", "sys/propertyList.json"},
                                                       {"property-help", "sys/propertyList.json"},
                                                       {"events", "sys/events.xml"},
                                                       {"custom-objects", "customObject.config"},
                                                       {"build-options", "sys/vc-set.json"},
                                                       {"functions", "sys/autoMatch_function.txt"},
                                                       {"completion-tokens", "sys/autoMatch_const.txt"}};
J reference(const fs::path &ide, const std::string &kind) {
    auto it = references.find(kind);
    require(it != references.end(), "Unknown reference kind");
    auto p = ide / L"data/config" / path(it->second);
    require(within(p, ide), "Reference escapes IDE");
    auto bytes = read(p, 4 * 1024 * 1024);
    auto text = decode(bytes).text;
    J items = array(), scopes = array(), source = object();
    source.set("path", pathText(p));
    source.set("sha256", digest(bytes));
    source.set("size", (int)bytes.size());
    if (kind == "snippets") {
        auto data = parseJson(text);
        require(data.isArr(), "Invalid snippet catalog");
        int i = 0;
        for (auto &entry : data.items()) {
            J r = object();
            r.set("id", std::to_string(i++));
            r.set("name", str(entry, "name"));
            r.set("comment", str(entry, "comment"));
            r.set("code", str(entry, "data"));
            items.push(r);
        }
    } else if (kind == "language" || kind == "property-help") {
        auto data = parseJson(text);
        if (kind == "property-help") {
            J help = get(data, "help");
            data = std::move(help);
        }
        for (auto &entry : data.fields()) {
            J r = object();
            r.set("id", entry.first);
            r.set("name", entry.first);
            r.set("text", entry.second);
            items.push(r);
        }
    } else if (kind == "build-options") {
        auto data = parseJson(text);
        for (auto &entry : data.fields()) {
            J r = object();
            r.set("id", str(entry.second, "xml_label"));
            r.set("name", entry.first);
            r.set("definition", entry.second);
            items.push(r);
        }
    } else if (kind == "properties") {
        auto data = parseJson(text);
        std::function<void(const J &, const std::string &, int)> walk =
            [&](const J &node, const std::string &scope, int depth) {
                require(depth < 32, "Property nesting too deep");
                J s = object();
                s.set("id", scope);
                scopes.push(s);
                for (auto &group : node.fields()) {
                    if (group.second.isObj()) {
                        walk(group.second, scope + "/" + group.first, depth + 1);
                        continue;
                    }
                    require(group.second.isArr(), "Invalid property group");
                    for (auto &field : group.second.items()) {
                        auto &f = field.items();
                        require(f.size() >= 5, "Invalid property field");
                        J r = object();
                        r.set("id", scope + "/" + group.first + "/" + f[2].asStr());
                        r.set("scope", scope);
                        r.set("group", group.first);
                        r.set("attribute", f[2]);
                        r.set("name", f[3]);
                        r.set("editor_type", f[0]);
                        r.set("flags", f[1]);
                        r.set("comment", f[4]);
                        r.set("help", get(get(data, "help"), f[2].asStr()));
                        r.set("choices", f.size() > 5 ? f[5] : array());
                        items.push(r);
                    }
                }
            };
        for (auto &family : data.fields())
            if (family.first != "help" && family.first != "comment")
                walk(family.second, family.first, 0);
    } else if (kind == "controls" || kind == "custom-objects" || kind == "events") {
        auto root = xml(bytes, kind == "controls");
        int index = 0;
        if (kind == "events") {
            std::function<void(const Xml &, const std::string &)> walk = [&](const Xml &node,
                                                                             const std::string &scope) {
                if (!scope.empty()) {
                    J s = object();
                    s.set("id", scope);
                    s.set("class_name", node.attr("className"));
                    scopes.push(s);
                }
                for (auto &child : node.children) {
                    if (child.tag != "item") {
                        walk(child, scope.empty() ? child.tag : scope + "/" + child.tag);
                        continue;
                    }
                    J r = object();
                    r.set("id", scope + "/" + child.attr("event"));
                    r.set("name", child.attr("event"));
                    r.set("scope", scope);
                    r.set("class_name", node.attr("className"));
                    r.set("declaration", child.attr("declare"));
                    r.set("remark", child.attr("remark"));
                    items.push(r);
                }
            };
            walk(root, "");
        } else
            for (auto &child : root.children) {
                J r = object();
                r.set("id", kind == "controls" ? child.tag : std::to_string(index++));
                r.set("name", child.attr(kind == "controls" ? "name" : "customName"));
                r.set("tag", child.tag);
                r.set("attributes", child.attributes());
                r.set("xml", child.dump());
                items.push(r);
            }
    } else {
        std::istringstream lines(text);
        std::string line;
        int n = 0;
        while (std::getline(lines, line)) {
            ++n;
            if (trim(line).empty())
                continue;
            J r = object();
            r.set("id", std::to_string(n));
            r.set("name", trim(line));
            r.set("text", line);
            r.set("line_number", n);
            items.push(r);
        }
    }
    std::set<std::string> ids;
    for (auto &item : items.items())
        require(ids.insert(str(item, "id")).second, "Duplicate reference identifier");
    J result = object();
    result.set("source", source);
    result.set("catalog", kind);
    result.set("items", items);
    result.set("scopes", scopes);
    return result;
}
} // namespace
J libraryTool(const std::string &op, Context &c) {
    const J &a = c.args;
    if (op.rfind("module_", 0) == 0) {
        auto catalog = moduleCatalog(c.ide);
        if (op == "module_dependencies")
            return modulePlan(catalog, str(a, "module_file"));
        if (op == "module_list" || op == "module_search") {
            J selected = array();
            std::set<std::string> used;
            if (!c.project.empty()) {
                auto info = Project(c.project).info();
                for (auto &entry : get(info, "modules").items())
                    used.insert(lower(str(entry, "path")));
            }
            for (auto item : catalog.items()) {
                bool inProject = used.count(lower(str(item, "file"))) != 0;
                if (flag(a, "project_only") && !inProject)
                    continue;
                bool match = !a.has("depends_on");
                for (auto &dep : get(item, "deps").items())
                    if (lower(dep.asStr()) == lower(str(a, "depends_on")))
                        match = true;
                if (!match)
                    continue;
                item.set("in_project", inProject);
                selected.push(item);
            }
            return page(selected, a, "modules");
        }
        auto name = str(a, "module_file");
        validName(name);
        Project project(c.requireProject());
        auto &block = project.root.ensure("modules");
        J changes = array();
        if (op == "module_remove") {
            auto n = block.children.size();
            block.children.erase(
                std::remove_if(block.children.begin(), block.children.end(),
                               [&](const Xml &item) { return lower(item.attr("path")) == lower(name); }),
                block.children.end());
            if (n != block.children.size() && !c.dry)
                project.save();
            J r = object();
            r.set("removed", n != block.children.size());
            return r;
        }
        auto plan = flag(a, "with_dependencies") ? modulePlan(catalog, name) : object();
        J add = array();
        if (flag(a, "with_dependencies")) {
            require(flag(plan, "ok"), plan.dump());
            add = get(plan, "modules");
        } else
            add.push(exact(catalog, name, "file"));
        for (auto &item : add.items()) {
            auto filename = str(item, "file");
            bool exists = false;
            for (auto &node : block.children)
                if (lower(node.attr("path")) == lower(filename))
                    exists = true;
            if (exists)
                continue;
            Xml node{"item"};
            node.attrs = {
                {"path", filename},
                {"name", lower(filename) == lower(name) ? str(a, "module_name", str(item, "name")) : str(item, "name")}};
            block.children.push_back(node);
            changes.push(J(filename));
        }
        if (!changes.items().empty() && !c.dry)
            project.save();
        J r = object();
        r.set("added", changes);
        r.set("project_file", pathText(project.file));
        r.set("modules", add);
        return r;
    }
    if (op.rfind("reference_", 0) == 0) {
        if (op == "reference_sources") {
            J result = object(), sources = array();
            int available = 0;
            for (auto &pair : references) {
                J s = object();
                s.set("catalog", pair.first);
                try {
                    auto data = reference(c.ide, pair.first);
                    s.set("available", true);
                    s.set("count", (int)get(data, "items").items().size());
                    s.set("source", get(data, "source"));
                    ++available;
                } catch (const std::exception &e) {
                    s.set("available", false);
                    s.set("error", std::string(e.what()));
                }
                sources.push(s);
            }
            result.set("sources", sources);
            result.set("available_count", available);
            return result;
        }
        auto data = reference(c.ide, str(a, "kind"));
        if (op == "reference_show") {
            J r = object();
            r.set("source", get(data, "source"));
            r.set("item", exact(get(data, "items"), str(a, "identifier")));
            return r;
        }
        J items = array();
        if (a.has("scope"))
            exact(get(data, "scopes"), str(a, "scope"));
        for (auto &item : get(data, "items").items())
            if (!a.has("scope") || str(item, "scope") == str(a, "scope"))
                items.push(item);
        auto r = page(items, a);
        r.set("source", get(data, "source"));
        r.set("scopes", get(data, "scopes"));
        return r;
    }
    if (op.rfind("theme_", 0) == 0) {
        auto root = c.ide / L"data/theme";
        J items = array();
        for (auto &file : files(root))
            if (lower(pathText(file.filename())) == "xctheme.config") {
                auto node = xml(read(file));
                require(node.tag == "xc_theme", "Invalid theme XML");
                auto rel = file.lexically_relative(root);
                rel.replace_extension();
                J r = object();
                r.set("id", generic(rel));
                r.set("name", pathText(file.parent_path().filename()));
                r.set("config_file", pathText(file));
                r.set("xml", node.dump());
                if (auto font = node.find("font")) {
                    r.set("general_font", font->attr("name"));
                    r.set("general_font_size", font->attr("size"));
                }
                if (auto editor = node.find("editor")) {
                    if (auto font = editor->find("font")) {
                        r.set("editor_font", font->attr("nameZh", font->attr("name")));
                        r.set("editor_font_size", font->attr("size"));
                    }
                    if (auto t = editor->find("tabSize"))
                        r.set("tab_size", t->attr("size"));
                }
                items.push(r);
            }
        return op == "theme_list" ? page(items, a, "themes") : exact(items, str(a, "theme_id"));
    }
    bool example = op.rfind("example_", 0) == 0;
    auto root = c.ide / (example ? L"data/示例" : L"data/template");
    J items = array();
    for (auto &file : files(root)) {
        if (example && lower(pathText(file.extension())) == ".xcproj") {
            try {
                J r = Project(file).info();
                r.set("id", generic(file.lexically_relative(root)));
                r.set("payload", pathText(file.parent_path()));
                items.push(r);
            } catch (const std::exception &) {
            }
        } else if (!example && pathText(file.filename()) == "template.config")
            try {
                auto node = xml(read(file));
                if (node.tag != "xc_template")
                    continue;
                std::map<std::string, std::string> fields;
                for (auto &group : node.children)
                    for (auto &child : group.children)
                        fields[child.tag] = trim(child.text);
                auto category = fields["type"];
                if (category != "皮肤" && category != "布局模板")
                    continue;
                if (a.has("category") && str(a, "category") != category)
                    continue;
                auto payload = workspace::resolved(file.parent_path() /
                                                   path(fields["path"].empty() ? "project" : fields["path"]));
                require(within(payload, file.parent_path()) && fs::is_directory(payload),
                        "Invalid template payload");
                J r = object();
                r.set("id", generic(file.parent_path().lexically_relative(root)));
                r.set("name", fields["name"]);
                r.set("category", category);
                r.set("payload", pathText(payload));
                r.set("config_file", pathText(file));
                r.set("explain", fields["explain"]);
                items.push(r);
            } catch (const std::exception &) {
            }
    }
    if (op == "example_list" || op == "ui_template_list")
        return page(items, a, example ? "examples" : "templates");
    auto entry = exact(items, str(a, example ? "example_id" : "template_id"));
    auto source = path(str(entry, "payload"));
    auto inventory = fileInventory(source);
    entry.set("files", inventory);
    entry.set("file_count", (int)inventory.items().size());
    if (op == "example_info" || op == "ui_template_info")
        return entry;
    auto name = str(a, "name");
    validName(name);
    auto dest = workspace::resolved(path(str(a, "directory"))) / path(name);
    require(!fs::exists(dest) && !within(dest, root),
            "Copy destination exists or is inside installed catalog");
    entry.set("destination", pathText(dest));
    fs::path newProject;
    if (example)
        newProject = dest / path(name + ".xcproj");
    if (!c.dry) {
        auto staging = dest.parent_path() / path(".xcmcp-" + unique());
        try {
            copyTree(source, staging);
            if (example) {
                auto original = staging / path(str(entry, "project_file")).filename();
                Project project(original);
                project.root.attrs["name"] = name;
                project.save();
                auto renamed = staging / path(name + ".xcproj");
                if (!samePath(original, renamed))
                    fs::rename(original, renamed);
            }
            fs::rename(staging, dest);
        } catch (...) {
            if (staging.parent_path() == dest.parent_path() &&
                staging.filename().wstring().rfind(L".xcmcp-", 0) == 0)
                fs::remove_all(staging);
            throw;
        }
    }
    if (example) {
        entry.set("project_file", pathText(newProject));
        if (!c.dry)
            c.session.select(newProject);
    }
    return entry;
}
} // namespace workspace
