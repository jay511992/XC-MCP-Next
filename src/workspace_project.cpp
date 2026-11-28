#include "workspace_internal.hpp"
#include <algorithm>
#include <set>

namespace workspace {
namespace {
std::string normalized(std::string s) {
    std::replace(s.begin(), s.end(), '/', '\\');
    return lower(s);
}
Xml &sourceBlock(Project &p) {
    if (auto block = p.root.find("codeExpand"))
        return *block;
    if (auto block = p.root.find("files"))
        return *block;
    return p.root.ensure("codeExpand");
}
J attrs(const Xml *p) {
    J a = array();
    if (p)
        for (auto &c : p->children)
            if (c.tag == "item")
                a.push(c.attributes());
    return a;
}
fs::path sourcePath(Project &p, const std::string &value, bool exists) {
    auto rel = path(value);
    require(!rel.empty() && !rel.has_root_path() && value.find(':') == std::string::npos,
            "Source must be project relative");
    for (auto &part : rel)
        require(part != L"..", "Source path traversal");
    auto ext = lower(pathText(rel.extension()));
    require(ext == ".xc" || ext == ".xcs", "Expected .xc or .xcs source");
    auto file = workspace::resolved(p.file.parent_path() / rel);
    require(within(file, p.file.parent_path()), "Source escapes project");
    if (exists)
        require(fs::is_regular_file(file), "Source not found: " + value);
    return file;
}
J configurations(Project &p) {
    J r = object(), items = array();
    auto vc = p.root.find("vc");
    require(vc && vc->find("setting"), "Project has no compiler settings");
    for (auto &c : vc->find("setting")->children)
        if (c.tag == "config") {
            J item = object(), platforms = array();
            item.set("name", c.attr("name"));
            item.set("active", c.attr("name") == vc->attr("config"));
            for (auto arch : {"x86", "x64"})
                if (auto node = c.find(arch)) {
                    J a = object();
                    a.set("platform", std::string(arch));
                    a.set("active", vc->attr("platform") == arch && c.attr("name") == vc->attr("config"));
                    a.set("common", node->find("common") ? node->find("common")->attributes() : object());
                    a.set("output", node->find("out") ? node->find("out")->attributes() : object());
                    platforms.push(a);
                }
            item.set("platforms", platforms);
            items.push(item);
        }
    r.set("project_file", pathText(p.file));
    r.set("active_configuration", vc->attr("config"));
    r.set("active_platform", vc->attr("platform"));
    r.set("configurations", items);
    return r;
}
void configure(Project &p, const J &args) {
    auto vc = p.root.find("vc");
    require(vc && vc->find("setting"), "Project has no compiler settings");
    auto config = str(args, "configuration", vc->attr("config")),
         platform = str(args, "platform", vc->attr("platform"));
    int matches = 0;
    for (auto &c : vc->find("setting")->children)
        if (c.tag == "config" && c.attr("name") == config) {
            require(c.find(platform) != nullptr, "Configuration has no requested platform");
            ++matches;
        }
    require(matches == 1, "Configuration must exist uniquely: " + config);
    vc->attrs["config"] = config;
    vc->attrs["platform"] = platform;
}
J breakpointList(Project &p) {
    J r = object(), items = array();
    int count = 0;
    if (auto block = p.root.find("breakpoints"))
        for (auto &f : block->children) {
            J file = object(), points = array();
            file.set("file", f.attr("value"));
            for (auto &i : f.children)
                if (i.tag == "item") {
                    J point = object();
                    int line = 0;
                    try {
                        line = std::stoi(i.attr("lineno"));
                    } catch (...) {
                    }
                    point.set("line", line);
                    points.push(point);
                    ++count;
                }
            file.set("breakpoints", points);
            items.push(file);
        }
    r.set("files", items);
    r.set("breakpoint_count", count);
    r.set("project_file", pathText(p.file));
    return r;
}
J sourceList(Project &p) {
    std::set<std::string> registered;
    for (auto &c : sourceBlock(p).children)
        registered.insert(normalized(c.attr("file")));
    J r = object(), entries = array();
    int count = 0;
    for (auto &f : files(p.file.parent_path())) {
        auto ext = lower(pathText(f.extension()));
        if (ext != ".xc" && ext != ".xcs")
            continue;
        auto rel = pathText(f.lexically_relative(p.file.parent_path()));
        bool found = registered.count(normalized(rel)) != 0;
        J item = object();
        item.set("file", rel);
        item.set("bytes", J((double)fs::file_size(f)));
        item.set("registered", found);
        count += found;
        entries.push(item);
    }
    r.set("project_file", pathText(p.file));
    r.set("sources", entries);
    r.set("registered_count", count);
    r.set("source_count", (int)entries.items().size());
    r.set("registered_entries", attrs(&sourceBlock(p)));
    return r;
}
} // namespace
J projectTool(const std::string &op, Context &c) {
    auto &a = c.args;
    if (op == "project_template_list") {
        auto root = c.ide / L"data/template/项目模板/炫语言";
        J items = array();
        for (auto &f : files(root))
            if (lower(pathText(f.extension())) == ".xcproj")
                try {
                    Project p(f);
                    J item = p.info();
                    auto rel = f.lexically_relative(root);
                    rel.replace_extension();
                    item.set("id", utf8(rel.generic_wstring()));
                    items.push(item);
                } catch (const std::exception &) {
                }
        return page(items, a, "templates");
    }
    if (op == "project_new") {
        auto name = str(a, "name");
        validName(name);
        auto dest = workspace::resolved(path(str(a, "directory"))) / path(name);
        require(!fs::exists(dest), "Project destination exists");
        auto root = c.ide / L"data/template/项目模板/炫语言";
        fs::path templateFile = root / L"空白窗口程序/空白窗口程序/project/template.xcproj";
        if (a.has("template_id")) {
            bool found = false;
            for (auto &f : files(root))
                if (f.extension() == L".xcproj") {
                    auto rel = f.lexically_relative(root);
                    rel.replace_extension();
                    if (normalized(pathText(rel)) == normalized(str(a, "template_id"))) {
                        require(!found, "Ambiguous template ID");
                        templateFile = f;
                        found = true;
                    }
                }
            require(found, "Template ID not found");
        }
        require(!within(dest, templateFile.parent_path()), "Destination is inside template");
        Project source(templateFile);
        source.root.attrs["name"] = name;
        J settings = a;
        if (!a.has("template_id")) {
            if (!a.has("configuration"))
                settings.set("configuration", std::string("发布版"));
            if (!a.has("platform"))
                settings.set("platform", std::string("x64"));
        }
        configure(source, settings);
        if (!a.has("template_id")) {
            auto configPath = c.ide / L"data/config/config.config";
            if (fs::exists(configPath)) {
                auto config = xml(read(configPath));
                auto sdk = config.find("vcDefaultSdk"), toolset = config.find("vcDefaultPlatformToolset");
                auto vc = source.root.find("vc");
                for (auto &item : vc->find("setting")->children)
                    if (item.attr("name") == vc->attr("config"))
                        for (auto arch : {"x86", "x64"})
                            if (auto n = item.find(arch)) {
                                auto &common = n->ensure("common");
                                if (sdk)
                                    common.attrs["sdk"] = sdk->attr("value");
                                if (toolset)
                                    common.attrs["platformToolset"] = toolset->attr("value");
                            }
            }
            auto &b = sourceBlock(source);
            bool found = false;
            for (auto &i : b.children)
                if (normalized(i.attr("file")) == "main.xc")
                    found = true;
            if (!found) {
                Xml item{"item"};
                item.attrs = {{"file", "main.xc"}, {"state", "1,"}};
                b.children.push_back(item);
            }
        }
        auto projectFile = dest / path(name + ".xcproj");
        auto bytes = source.serialized(false);
        if (c.dry) {
            J r = source.info();
            r.set("project_file", pathText(projectFile));
            return r;
        }
        auto staging = dest.parent_path() / path(".xcmcp-" + unique());
        try {
            copyTree(templateFile.parent_path(), staging);
            auto copied = staging / templateFile.filename();
            write(copied, bytes);
            auto target = staging / path(name + ".xcproj");
            if (!samePath(copied, target))
                fs::rename(copied, target);
            fs::rename(staging, dest);
        } catch (...) {
            if (staging.parent_path() == dest.parent_path() &&
                staging.filename().wstring().rfind(L".xcmcp-", 0) == 0)
                fs::remove_all(staging);
            throw;
        }
        auto result = Project(projectFile).info();
        c.session.select(projectFile);
        c.project = projectFile;
        return result;
    }
    if (op == "project_list") {
        J list = array();
        for (auto &p : files(workspace::resolved(path(str(a, "directory"))), flag(a, "recursive")))
            if (lower(pathText(p.extension())) == ".xcproj")
                list.push(Project(p).info());
        J r = object();
        r.set("projects", list);
        r.set("count", (int)list.items().size());
        return r;
    }
    if (op.rfind("editor_", 0) == 0) {
        auto p = c.resolve(str(a, "path"), flag(a, "allow_outside_project"));
        bool existed = fs::exists(p);
        Text format;
        if (existed)
            format = decode(read(p));
        else {
            auto ext = lower(pathText(p.extension()));
            format.bom = format.crlf = (ext == ".xc" || ext == ".xh" || ext == ".xcs" || ext == ".h" ||
                                        ext == ".hpp" || ext == ".cpp" || ext == ".cc");
        }
        J r = object();
        r.set("path", pathText(p));
        if (op == "editor_read") {
            require(existed, "Text file not found");
            r.set("content", format.text);
        } else {
            auto input = path(str(a, "input_file"));
            if (input.is_relative())
                input = (c.project.empty() ? c.ide : c.project.parent_path()) / input;
            auto text = decode(read(input)).text;
            if (flag(a, "no_bom")) {
                format.encoding = "utf-8";
                format.bom = false;
            }
            auto bytes = encode(text, format);
            require(bytes.size() <= kFileSizeLimit, "Encoded file exceeds size limit: " + pathText(p));
            if (!c.dry) {
                write(p, bytes);
                require(read(p) == bytes, "Write verification failed");
            }
            r.set("bytes", (int)bytes.size());
            r.set("sha256", digest(bytes));
            r.set("created", !existed);
            r.set("verified", !c.dry);
        }
        r.set("encoding", format.encoding);
        r.set("bom", format.bom);
        r.set("crlf", format.crlf);
        if (op == "editor_read") {
            auto raw = read(p);
            r.set("bytes", (int)raw.size());
            r.set("sha256", digest(raw));
        }
        return r;
    }
    Project p(c.requireProject());
    J r = object();
    r.set("project_file", pathText(p.file));
    if (op == "project_info" || op == "project_open") {
        auto info = p.info();
        if (op == "project_open" && !c.dry)
            c.session.select(p.file);
        return info;
    }
    if (op == "project_config_list")
        return configurations(p);
    if (op == "project_config_set") {
        require(a.has("configuration") || a.has("platform"), "Specify configuration or platform");
        configure(p, a);
        if (!c.dry)
            p.save();
        return configurations(p);
    }
    if (op == "project_sources_list")
        return sourceList(p);
    bool remove = op.size() > 7 && op.substr(op.size() - 7) == "_remove";
    if (op == "project_sources_add" || op == "project_sources_remove") {
        auto f = sourcePath(p, str(a, "source_path"), !remove);
        auto relative = pathText(f.lexically_relative(p.file.parent_path()));
        auto &b = sourceBlock(p);
        bool found = false;
        for (auto &i : b.children)
            if (i.tag == "item" && normalized(i.attr("file")) == normalized(relative))
                found = true;
        if (remove)
            b.children.erase(std::remove_if(b.children.begin(), b.children.end(),
                                            [&](const Xml &i) {
                                                return i.tag == "item" &&
                                                       normalized(i.attr("file")) == normalized(relative);
                                            }),
                             b.children.end());
        else if (!found) {
            Xml node{"item"};
            node.attrs = {{"file", relative}, {"state", "1,"}};
            b.children.push_back(node);
        }
        bool changed = remove ? found : !found;
        if (changed && !c.dry)
            p.save();
        r.set(remove ? "removed" : "added", changed);
        r.set("source_deleted", false);
        r.set("file", relative);
        r.set("files", attrs(&b));
        return r;
    }
    if (op == "project_breakpoints_list")
        return breakpointList(p);
    if (op == "project_debug_list") {
        r.set("watches", attrs(p.root.find("watches")));
        J marks = array();
        if (auto b = p.root.find("bookmarks"))
            for (auto &f : b->children)
                for (auto &i : f.children) {
                    J item = i.attributes();
                    item.set("file", f.attr("value"));
                    marks.push(item);
                }
        r.set("bookmarks", marks);
        r.set("breakpoints", breakpointList(p));
        return r;
    }
    if (op.rfind("project_breakpoints_", 0) == 0 || op.rfind("project_debug_", 0) == 0) {
        bool watch = op.find("_watch_") != std::string::npos;
        auto kind = watch                                        ? "watches"
                    : op.find("_bookmark_") != std::string::npos ? "bookmarks"
                                                                 : "breakpoints";
        auto value = str(a, watch ? "expression" : "source_path");
        int line = number(a, "line");
        if (watch)
            require(!value.empty() && value.find_first_of("\r\n") == std::string::npos,
                    "Watch expression must be single-line");
        else {
            auto f = sourcePath(p, value, !remove);
            value = pathText(f.lexically_relative(p.file.parent_path()));
            if (!remove) {
                auto content = decode(read(f)).text;
                int lines = (int)std::count(content.begin(), content.end(), '\n') +
                            (!content.empty() && content.back() != '\n');
                require(line >= 1 && line <= lines, "Source line out of range");
            }
        }
        auto &block = p.root.ensure(kind);
        Xml *target = &block;
        if (!watch) {
            target = nullptr;
            for (auto &f : block.children)
                if (normalized(f.attr("value")) == normalized(value))
                    target = &f;
            if (!target && !remove) {
                Xml file{"file"};
                file.attrs["value"] = value;
                block.children.push_back(file);
                target = &block.children.back();
            }
        }
        bool found = false;
        auto attr = watch ? "name" : "lineno";
        auto match = watch ? value : std::to_string(line);
        if (target) {
            for (auto &item : target->children)
                if (item.tag == "item" && lower(item.attr(attr)) == lower(match))
                    found = true;
            if (remove)
                target->children.erase(std::remove_if(target->children.begin(), target->children.end(),
                                                      [&](const Xml &item) {
                                                          return item.tag == "item" &&
                                                                 lower(item.attr(attr)) == lower(match);
                                                      }),
                                       target->children.end());
            else if (!found) {
                Xml item{"item"};
                item.attrs[attr] = match;
                target->children.push_back(item);
            }
        }
        if (!watch && remove)
            block.children.erase(
                std::remove_if(block.children.begin(), block.children.end(),
                               [](const Xml &x) { return x.tag == "file" && x.children.empty(); }),
                block.children.end());
        bool changed = remove ? found : !found;
        if (changed)
            p.save(c.dry);
        r.set("changed", changed);
        r.set("added", !remove && changed);
        r.set("removed", remove && changed);
        return r;
    }
    if (op == "project_doctor") {
        auto result = assetTool("interface_check", c);
        J diagnostics = get(result, "diagnostics");
        if (!diagnostics.isArr())
            diagnostics = array();
        auto info = p.info();
        if (!get(info, "modules").items().empty()) {
            try {
                auto catalog = moduleCatalog(c.ide, true);
                std::map<std::string, int> installed;
                for (auto &module : catalog.items())
                    ++installed[lower(str(module, "file"))];
                for (auto &entry : get(info, "modules").items()) {
                    auto reference = str(entry, "path");
                    int matches = installed[lower(pathText(path(reference).filename()))];
                    if (matches == 1)
                        continue;
                    J diagnostic = object();
                    diagnostic.set("severity", std::string(matches ? "warning" : "error"));
                    diagnostic.set("code", std::string(matches ? "ambiguous-module" : "missing-module"));
                    diagnostic.set("file", pathText(p.file));
                    diagnostic.set("module", reference);
                    diagnostics.push(diagnostic);
                }
            } catch (const std::exception &error) {
                J diagnostic = object();
                diagnostic.set("severity", std::string("error"));
                diagnostic.set("code", std::string("module-catalog-unavailable"));
                diagnostic.set("message", std::string(error.what()));
                diagnostics.push(diagnostic);
            }
        }
        for (auto &entry : get(info, "files").items()) {
            auto f = p.file.parent_path() / path(str(entry, "file"));
            if (!within(f, p.file.parent_path()) || !fs::is_regular_file(f)) {
                J d = object();
                d.set("severity", std::string("error"));
                d.set("code", std::string("missing-source"));
                d.set("file", str(entry, "file"));
                diagnostics.push(d);
            }
        }
        int errors = 0;
        for (auto &d : diagnostics.items())
            if (str(d, "severity") == "error")
                ++errors;
        result.set("diagnostics", diagnostics);
        result.set("errorCount", errors);
        result.set("ok", errors == 0);
        return result;
    }
    throw std::runtime_error("Unknown project operation: " + op);
}
} // namespace workspace
