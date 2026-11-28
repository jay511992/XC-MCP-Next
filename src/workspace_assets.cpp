#include "workspace_internal.hpp"
#include <algorithm>
#include <functional>
#include <iomanip>
#include <set>
#include <sstream>

namespace workspace {
namespace {
uint16_t u16(const std::string &s, size_t p) {
    require(p <= s.size() && s.size() - p >= 2, "Truncated ZIP");
    return (unsigned char)s[p] | (unsigned char)s[p + 1] << 8;
}
uint32_t u32(const std::string &s, size_t p) {
    return u16(s, p) | (uint32_t)u16(s, p + 2) << 16;
}
uint32_t crc32(const std::string &s) {
    uint32_t crc = ~0u;
    for (unsigned char c : s) {
        crc ^= c;
        for (int i = 0; i < 8; ++i)
            crc = (crc >> 1) ^ (0xedb88320u & -(int)(crc & 1));
    }
    return ~crc;
}
struct Bits {
    const std::string &data;
    size_t pos = 0;
    unsigned bit = 0;
    unsigned take(unsigned n) {
        unsigned r = 0;
        for (unsigned i = 0; i < n; ++i) {
            require(pos < data.size(), "Truncated DEFLATE stream");
            r |= ((data[pos] >> bit) & 1) << i;
            if (++bit == 8) {
                bit = 0;
                ++pos;
            }
        }
        return r;
    }
    void align() {
        if (bit) {
            bit = 0;
            ++pos;
        }
    }
};
struct Huffman {
    std::map<unsigned, unsigned> codes;
    unsigned maximum = 0;
    explicit Huffman(const std::vector<unsigned> &lengths) {
        unsigned counts[16] = {}, next[16] = {};
        for (auto n : lengths) {
            require(n <= 15, "Invalid DEFLATE code length");
            if (n) {
                ++counts[n];
                maximum = std::max(maximum, n);
            }
        }
        unsigned code = 0;
        int left = 1;
        for (unsigned n = 1; n <= 15; ++n) {
            left = left * 2 - (int)counts[n];
            require(left >= 0, "Oversubscribed DEFLATE tree");
            code = (code + counts[n - 1]) << 1;
            next[n] = code;
        }
        for (unsigned symbol = 0; symbol < lengths.size(); ++symbol)
            if (auto n = lengths[symbol])
                codes[(1u << n) | next[n]++] = symbol;
    }
    unsigned read(Bits &bits) const {
        unsigned code = 0;
        for (unsigned n = 1; n <= maximum; ++n) {
            code = (code << 1) | bits.take(1);
            auto it = codes.find((1u << n) | code);
            if (it != codes.end())
                return it->second;
        }
        throw std::runtime_error("Invalid DEFLATE symbol");
    }
};
std::string inflate(const std::string &input, size_t expected) {
    require(expected <= 8 * 1024 * 1024, "ZIP member exceeds size limit");
    Bits bits{input};
    std::string out;
    out.reserve(expected);
    bool final = false;
    const unsigned lenBase[] = {3,  4,  5,  6,  7,  8,  9,  10, 11,  13,  15,  17,  19,  23, 27,
                                31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258};
    const unsigned lenBits[] = {0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2,
                                2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0};
    const unsigned distBase[] = {1,    2,    3,    4,    5,    7,    9,    13,    17,    25,
                                 33,   49,   65,   97,   129,  193,  257,  385,   513,   769,
                                 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577};
    const unsigned distBits[] = {0, 0, 0, 0, 1, 1, 2, 2,  3,  3,  4,  4,  5,  5,  6,
                                 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13};
    while (!final) {
        final = bits.take(1) != 0;
        unsigned type = bits.take(2);
        require(type < 3, "Reserved DEFLATE block type");
        if (type == 0) {
            bits.align();
            unsigned n = bits.take(16), inverse = bits.take(16);
            require((n ^ inverse) == 65535 && n <= expected - out.size(), "Invalid stored DEFLATE block");
            for (unsigned i = 0; i < n; ++i)
                out += (char)bits.take(8);
            continue;
        }
        std::vector<unsigned> literal, distance;
        if (type == 1) {
            literal.resize(288);
            for (unsigned i = 0; i < 288; ++i)
                literal[i] = i < 144 ? 8 : i < 256 ? 9 : i < 280 ? 7 : 8;
            distance.assign(32, 5);
        } else {
            unsigned nl = bits.take(5) + 257, nd = bits.take(5) + 1, nc = bits.take(4) + 4;
            require(nl <= 286, "Invalid DEFLATE literal count");
            unsigned order[] = {16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15};
            std::vector<unsigned> c(19);
            for (unsigned i = 0; i < nc; ++i)
                c[order[i]] = bits.take(3);
            Huffman lengths(c);
            std::vector<unsigned> all;
            while (all.size() < nl + nd) {
                unsigned v = lengths.read(bits);
                if (v < 16)
                    all.push_back(v);
                else {
                    require(v <= 18 && (v != 16 || !all.empty()), "Invalid DEFLATE repeat");
                    unsigned n = bits.take(v == 16   ? 2
                                           : v == 17 ? 3
                                                     : 7) +
                                 (v == 18 ? 11 : 3),
                             last = v == 16 ? all.back() : 0;
                    require(n <= nl + nd - all.size(), "DEFLATE repeat overflow");
                    all.insert(all.end(), n, last);
                }
            }
            literal.assign(all.begin(), all.begin() + nl);
            distance.assign(all.begin() + nl, all.end());
            require(literal[256] != 0, "DEFLATE end symbol missing");
        }
        Huffman lit(literal), dist(distance);
        while (true) {
            unsigned sym = lit.read(bits);
            if (sym == 256)
                break;
            if (sym < 256) {
                require(out.size() < expected, "DEFLATE output exceeds declared size");
                out += (char)sym;
                continue;
            }
            require(sym >= 257 && sym <= 285, "Invalid DEFLATE length symbol");
            unsigned index = sym - 257, n = lenBase[index] + bits.take(lenBits[index]), d = dist.read(bits);
            require(d < 30, "Invalid DEFLATE distance symbol");
            unsigned offset = distBase[d] + bits.take(distBits[d]);
            require(offset <= out.size() && n <= expected - out.size(), "Invalid DEFLATE back reference");
            for (unsigned i = 0; i < n; ++i)
                out += out[out.size() - offset];
        }
    }
    require(out.size() == expected, "ZIP uncompressed size mismatch");
    return out;
}
struct Entry {
    std::string name;
    uint32_t compressed, size, crc, offset, external;
    unsigned method, flags;
    bool directory;
    J problems = array();
};
struct Zip {
    static constexpr size_t maxBytes = 64 * 1024 * 1024;
    std::string data;
    std::vector<Entry> entries;
    explicit Zip(const fs::path &p) : data(read(p, maxBytes)) {
        require(data.size() >= 22, "Invalid ZIP footer");
        size_t eocd = data.size() - 22, first = data.size() > 65557 ? data.size() - 65557 : 0;
        while (u32(data, eocd) != 0x06054b50 || eocd + 22 + u16(data, eocd + 20) != data.size()) {
            require(eocd > first, "ZIP footer not found");
            --eocd;
        }
        require(u16(data, eocd + 4) == 0 && u16(data, eocd + 6) == 0 &&
                    u16(data, eocd + 8) == u16(data, eocd + 10),
                "Split ZIP archives are unsupported");
        unsigned count = u16(data, eocd + 10);
        require(count <= 10000, "Too many ZIP entries");
        size_t central = u32(data, eocd + 16), length = u32(data, eocd + 12);
        require(central <= eocd && length <= eocd - central, "Invalid ZIP central directory");
        size_t pos = central;
        std::map<std::string, unsigned> names;
        for (unsigned i = 0; i < count; ++i) {
            require(pos <= eocd && eocd - pos >= 46 && u32(data, pos) == 0x02014b50, "Invalid ZIP entry");
            unsigned n = u16(data, pos + 28), extra = u16(data, pos + 30), comment = u16(data, pos + 32);
            require((size_t)n + extra + comment <= eocd - pos - 46, "Truncated ZIP entry");
            Entry entry;
            entry.flags = u16(data, pos + 8);
            entry.method = u16(data, pos + 10);
            entry.crc = u32(data, pos + 16);
            entry.compressed = u32(data, pos + 20);
            entry.size = u32(data, pos + 24);
            entry.external = u32(data, pos + 38);
            entry.offset = u32(data, pos + 42);
            entry.name = data.substr(pos + 46, n);
            if (!(entry.flags & 0x800)) {
                int chars =
                    MultiByteToWideChar(437, 0, entry.name.data(), (int)entry.name.size(), nullptr, 0);
                std::wstring w(chars, 0);
                MultiByteToWideChar(437, 0, entry.name.data(), (int)entry.name.size(), w.data(), chars);
                entry.name = utf8(w);
            } else
                wide(entry.name);
            std::replace(entry.name.begin(), entry.name.end(), '\\', '/');
            entry.directory = !entry.name.empty() && entry.name.back() == '/';
            std::string key = entry.name;
            if (entry.directory)
                key.pop_back();
            ++names[lower(key)];
            try {
                require(!key.empty() && key.front() != '/', "unsafe-path");
                std::istringstream segments(key);
                std::string part;
                while (std::getline(segments, part, '/'))
                    validName(part);
            } catch (const std::exception &) {
                entry.problems.push(J(std::string("unsafe-path")));
            }
            if (entry.flags & 1)
                entry.problems.push(J(std::string("encrypted")));
            if ((entry.external >> 16 & 0170000) == 0120000)
                entry.problems.push(J(std::string("symlink")));
            if (entry.size > 8 * 1024 * 1024)
                entry.problems.push(J(std::string("member-too-large")));
            if (entry.method != 0 && entry.method != 8)
                entry.problems.push(J(std::string("unsupported-compression")));
            entries.push_back(entry);
            pos += 46 + n + extra + comment;
        }
        require(pos == central + length, "ZIP central directory size mismatch");
        for (auto &entry : entries) {
            auto key = entry.name;
            if (entry.directory)
                key.pop_back();
            if (names[lower(key)] != 1)
                entry.problems.push(J(std::string("ambiguous-name")));
        }
    }
    J catalog() const {
        J a = array();
        for (auto &e : entries) {
            J i = object();
            i.set("id", e.name);
            i.set("original_name", e.name);
            i.set("bytes", J((double)e.size));
            i.set("compressed_bytes", J((double)e.compressed));
            i.set("directory", e.directory);
            i.set("compression", (int)e.method);
            i.set("problems", e.problems);
            i.set("readable", !e.directory && e.problems.items().empty());
            i.set("crc_verified", false);
            a.push(i);
        }
        return a;
    }
    std::string member(const std::string &name) const {
        const Entry *entry = nullptr;
        for (auto &e : entries)
            if (e.name == name) {
                require(!entry, "Ambiguous ZIP member");
                entry = &e;
            }
        require(entry, "ZIP member not found");
        return member(*entry);
    }
    std::string member(const Entry &e) const {
        require(!e.directory && e.problems.items().empty(),
                "ZIP member is not readable: " + e.problems.dump());
        size_t pos = e.offset;
        require(u32(data, pos) == 0x04034b50, "Invalid ZIP local header");
        require(u16(data, pos + 8) == e.method && u16(data, pos + 6) == e.flags, "ZIP header mismatch");
        size_t start = pos + 30 + u16(data, pos + 26) + u16(data, pos + 28);
        require(start <= data.size() && e.compressed <= data.size() - start, "Truncated ZIP member");
        auto packed = data.substr(start, e.compressed);
        auto bytes = e.method == 0 ? packed : inflate(packed, e.size);
        require(bytes.size() == e.size && crc32(bytes) == e.crc, "ZIP member CRC or size mismatch");
        return bytes;
    }
};
J sourceInfo(const fs::path &p, const std::string &bytes) {
    J r = object();
    r.set("path", pathText(p));
    r.set("bytes", (int)bytes.size());
    r.set("sha256", digest(bytes));
    return r;
}
std::string document(Context &c, J &source) {
    auto p = c.resolve(str(c.args, "path"));
    auto bytes = c.args.has("member") ? Zip(p).member(str(c.args, "member")) : read(p, 4 * 1024 * 1024);
    require(bytes.size() <= 4 * 1024 * 1024, "XML size limit exceeded");
    source = sourceInfo(p, bytes);
    if (c.args.has("member")) {
        source.set("member", str(c.args, "member"));
        source.set("crc_verified", true);
    }
    return bytes;
}
J nodes(const Xml &root) {
    J items = array();
    std::function<void(const Xml &, std::string, std::string, int)> walk =
        [&](const Xml &n, std::string id, std::string parent, int depth) {
            require(items.items().size() < 20000, "Too many XML nodes");
            J i = object();
            i.set("id", id);
            i.set("parent", parent.empty() ? J() : J(parent));
            i.set("depth", depth);
            i.set("tag", n.tag);
            i.set("name", n.attr("name"));
            i.set("attributes", n.attributes());
            i.set("child_count", (int)n.children.size());
            i.set("text", n.text);
            i.set("xml", n.dump());
            items.push(i);
            for (size_t j = 0; j < n.children.size(); ++j)
                walk(n.children[j], id + "/" + std::to_string(j), id, depth + 1);
        };
    walk(root, "0", "", 0);
    return items;
}
const std::set<std::string> layoutTags = {"windowUI", "layoutPanel", "xc_template_list", "xc_template_listBox",
                                          "xc_template_listView", "xc_template_tree", "xc_template_object"};
Xml layoutRoot(const Xml &fragment) {
    Xml root;
    for (auto &n : fragment.children)
        if (n.tag != "head") {
            require(root.tag.empty() && layoutTags.count(n.tag), "Expected one native layout root");
            root = n;
        }
    require(!root.tag.empty(), "No native layout root");
    return root;
}
Xml layout(const std::string &bytes) {
    return layoutRoot(xml(bytes, true));
}
Xml discoverLayout(const fs::path &relative, const std::string &bytes) {
    if (lower(pathText(relative.filename())) == "main.xml")
        return layout(bytes);
    for (auto &part : relative.parent_path())
        if (part == L"布局文件")
            return layout(bytes);
    std::string text;
    try {
        text = decode(bytes).text;
    } catch (const std::runtime_error &) {
        return {};
    }
    if (text.find("<head") == std::string::npos && text.find("<windowUI") == std::string::npos &&
        text.find("<layoutPanel") == std::string::npos && text.find("<xc_template_") == std::string::npos)
        return {};
    auto fragment = xml(text, true);
    for (auto &node : fragment.children)
        if (node.tag == "head" || layoutTags.count(node.tag))
            return layoutRoot(fragment);
    return {};
}
void collectResources(const Xml &node, std::set<std::string> &resources) {
    if (!node.attr("name").empty())
        resources.insert(node.attr("name"));
    for (auto &child : node.children)
        collectResources(child, resources);
}
J inspectUiZip(const fs::path &file, std::set<std::string> &resources, J &diagnostics) {
    J item = object(), layoutMembers = array(), resourceMembers = array();
    item.set("path", pathText(file));
    item.set("entryCount", 0);
    std::string member;
    bool budgetExceeded = false;
    try {
        Zip zip(file);
        item.set("entryCount", (int)zip.entries.size());
        size_t total = 0;
        for (auto &entry : zip.entries) {
            member = entry.name;
            require(entry.problems.items().empty(), "Unreadable ZIP entry: " + entry.problems.dump());
            if (entry.size > Zip::maxBytes - total) {
                budgetExceeded = true;
                throw std::runtime_error("UI ZIP not verified: total uncompressed size exceeds the 64 MiB verification budget");
            }
            total += entry.size;
        }
        for (auto &entry : zip.entries) {
            member = entry.name;
            if (entry.directory)
                continue;
            auto bytes = zip.member(entry);
            auto relative = path(member);
            if (lower(pathText(relative.extension())) == ".xml") {
                if (!discoverLayout(relative, bytes).tag.empty())
                    layoutMembers.push(J(member));
            } else if (lower(pathText(relative.filename())) == "resource.res") {
                auto root = xml(bytes);
                require(root.tag == "resources", "Expected resources root");
                collectResources(root, resources);
                resourceMembers.push(J(member));
            }
        }
        item.set("valid", true);
    } catch (const std::exception &error) {
        item.set("valid", false);
        J diagnostic = object();
        diagnostic.set("severity", std::string("error"));
        diagnostic.set("code", std::string(budgetExceeded ? "ui-zip-budget" : "ui-zip"));
        diagnostic.set("file", pathText(file));
        if (!member.empty())
            diagnostic.set("member", member);
        diagnostic.set("message", std::string(error.what()));
        if (budgetExceeded)
            diagnostic.set("integrity_failure", false);
        diagnostics.push(diagnostic);
    }
    item.set("layoutCount", (int)layoutMembers.items().size());
    item.set("resourceCount", (int)resourceMembers.items().size());
    item.set("layoutMembers", std::move(layoutMembers));
    item.set("resourceMembers", std::move(resourceMembers));
    return item;
}
} // namespace
J assetTool(const std::string &op, Context &c) {
    auto &a = c.args;
    if (op.rfind("archive_", 0) == 0) {
        auto p = c.resolve(str(a, "path"));
        Zip zip(p);
        if (op == "archive_list") {
            auto r = page(zip.catalog(), a);
            r.set("source", sourceInfo(p, zip.data));
            r.set("entry_count", (int)zip.entries.size());
            return r;
        }
        auto bytes = zip.member(str(a, "member"));
        J r = object(), source = sourceInfo(p, bytes);
        source.set("member", str(a, "member"));
        source.set("crc_verified", true);
        r.set("source", source);
        if (op == "archive_read") {
            auto t = decode(bytes);
            for (unsigned char v : t.text)
                require(v >= 32 || v == '\r' || v == '\n' || v == '\t',
                        "ZIP member contains binary controls");
            r.set("content", t.text);
            r.set("encoding", t.encoding);
            r.set("bom", t.bom);
            r.set("crlf", t.crlf);
        } else {
            auto target = workspace::resolved(path(str(a, "output")));
            require(!within(target, c.ide) && !fs::exists(target),
                    "Export destination exists or is inside IDE");
            if (!c.dry)
                write(target, bytes, false);
            r.set("destination", pathText(target));
            r.set("created", !c.dry);
        }
        return r;
    }
    if (op == "interface_list" || op == "interface_check") {
        auto project = c.requireProject();
        J layouts = array(), archives = array(), diagnostics = array();
        int validArchives = 0;
        std::set<std::string> resources;
        auto inventory = files(project.parent_path(), true, flag(a, "include_generated"));
        for (auto &p : inventory)
            if (lower(pathText(p.filename())) == "ui_zip.zip") {
                auto archive = inspectUiZip(p, resources, diagnostics);
                validArchives += flag(archive, "valid");
                archives.push(archive);
            } else if (lower(pathText(p.extension())) == ".res")
                try {
                    auto root = xml(read(p, 4 * 1024 * 1024));
                    if (root.tag == "resources")
                        collectResources(root, resources);
                } catch (const std::exception &e) {
                    J d = object();
                    d.set("severity", std::string("error"));
                    d.set("file", pathText(p));
                    d.set("message", std::string(e.what()));
                    diagnostics.push(d);
                }
        for (auto &p : inventory)
            if (lower(pathText(p.extension())) == ".xml")
                try {
                    auto root = discoverLayout(p.lexically_relative(project.parent_path()), read(p, 4 * 1024 * 1024));
                    if (root.tag.empty())
                        continue;
                    auto entries = nodes(root);
                    J item = object();
                    item.set("path", pathText(p));
                    item.set("root", root.tag);
                    item.set("nodeCount", (int)entries.items().size());
                    layouts.push(item);
                    std::set<std::string> names;
                    for (auto &n : entries.items()) {
                        auto name = str(n, "name");
                        if (!name.empty() && !names.insert(name).second) {
                            J d = object();
                            d.set("severity", std::string("warning"));
                            d.set("message", "Duplicate node name: " + name);
                            diagnostics.push(d);
                        }
                        for (auto &attr : get(n, "attributes").fields()) {
                            auto value = attr.second.asStr();
                            if (value.size() > 1 && value.front() == '@' &&
                                !resources.count(value.substr(1))) {
                                J d = object();
                                d.set("severity", std::string("warning"));
                                d.set("message", "Unresolved resource: " + value);
                                diagnostics.push(d);
                            }
                        }
                    }
                } catch (const std::exception &e) {
                    J d = object();
                    d.set("severity", std::string("error"));
                    d.set("file", pathText(p));
                    d.set("message", std::string(e.what()));
                    diagnostics.push(d);
                }
        int errors = 0;
        for (auto &d : diagnostics.items())
            errors += str(d, "severity") == "error";
        J r = object();
        r.set("ok", errors == 0);
        r.set("layouts", layouts);
        r.set("layoutCount", (int)layouts.items().size());
        r.set("uiZipCount", (int)archives.items().size());
        r.set("validUiZipCount", validArchives);
        r.set("uiArchives", std::move(archives));
        r.set("diagnostics", diagnostics);
        r.set("errorCount", errors);
        return r;
    }
    J source;
    auto bytes = document(c, source);
    J entries = array();
    bool resource = op.rfind("resource_", 0) == 0;
    if (resource) {
        auto root = xml(bytes);
        require(root.tag == "resources", "Expected resources root");
        bool kindFound = !a.has("kind");
        for (size_t s = 0; s < root.children.size(); ++s) {
            auto &section = root.children[s];
            if (section.tag == str(a, "kind"))
                kindFound = true;
            std::function<void(const Xml &, std::string)> walk = [&](const Xml &n, std::string id) {
                if (n.tag == "folder") {
                    for (size_t j = 0; j < n.children.size(); ++j)
                        walk(n.children[j], id + "/" + std::to_string(j));
                    return;
                }
                J i = object();
                i.set("id", id);
                i.set("kind", section.tag);
                i.set("tag", n.tag);
                i.set("name", n.attr("name"));
                i.set("attributes", n.attributes());
                i.set("xml", n.dump());
                entries.push(i);
            };
            for (size_t j = 0; j < section.children.size(); ++j)
                walk(section.children[j], std::to_string(s) + "/" + std::to_string(j));
        }
        require(kindFound, "Resource kind not found");
    } else
        entries = nodes(layout(bytes));
    if (op == "resource_show" || op == "interface_node") {
        for (auto &item : entries.items())
            if (str(item, "id") == str(a, "identifier")) {
                J r = object();
                r.set("source", source);
                r.set("item", item);
                r.set("xml", get(item, "xml"));
                return r;
            }
        throw std::runtime_error("XML node identifier not found");
    }
    require(!a.has("value") || a.has("attribute"), "value requires attribute");
    J filtered = array();
    for (auto &i : entries.items()) {
        if (a.has("kind") && str(i, "kind") != str(a, "kind"))
            continue;
        if (a.has("tag") && str(i, "tag") != str(a, "tag"))
            continue;
        if (a.has("attribute") && !get(i, "attributes").has(str(a, "attribute")))
            continue;
        if (a.has("value") && str(get(i, "attributes"), str(a, "attribute")) != str(a, "value"))
            continue;
        filtered.push(i);
    }
    auto r = page(filtered, a);
    r.set("source", source);
    r.set("node_count", (int)entries.items().size());
    return r;
}
} // namespace workspace
