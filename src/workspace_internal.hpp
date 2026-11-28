#pragma once
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include "json.hpp"
#include <filesystem>
#include <map>
#include <memory>
#include <mutex>
#include <stdexcept>
#include <vector>
#include <windows.h>

namespace workspace {
namespace fs = std::filesystem;
using J = js::Value;
inline J object() {
    return J::obj();
}
inline J array() {
    return J::arr();
}
inline const J &get(const J &v, const std::string &k) {
    static const J empty;
    auto p = v.find(k);
    return p ? *p : empty;
}
inline std::string str(const J &v, const std::string &k, const std::string &d = "") {
    return get(v, k).asStr(d);
}
inline bool flag(const J &v, const std::string &k, bool d = false) {
    return get(v, k).asBool(d);
}
inline int number(const J &v, const std::string &k, int d = 0) {
    return get(v, k).asInt(d);
}
inline void require(bool b, const std::string &message) {
    if (!b)
        throw std::runtime_error(message);
}
std::wstring wide(const std::string &);
std::string utf8(const std::wstring &);
std::string pathText(const fs::path &);
fs::path path(const std::string &);
fs::path resolved(const fs::path &);
fs::path native(const fs::path &);
bool within(const fs::path &, const fs::path &);
bool samePath(const fs::path &, const fs::path &);
std::string lower(std::string);
inline constexpr size_t kFileSizeLimit = 32 * 1024 * 1024;
std::string read(const fs::path &, size_t limit = kFileSizeLimit);
void write(const fs::path &, const std::string &, bool replace = true);
std::string digest(const std::string &);
std::string unique();
fs::path hostRoot();
fs::path pluginPath();
std::vector<fs::path> files(const fs::path &, bool recursive = true, bool generated = false);
void copyTree(const fs::path &, const fs::path &);
void validName(const std::string &);
J parseJson(const std::string &);
struct Text {
    std::string text, encoding = "utf-8";
    bool bom = false, crlf = false;
};
Text decode(const std::string &);
std::string encode(const std::string &, const Text &);
struct Xml {
    std::string tag, text;
    std::map<std::string, std::string> attrs;
    std::vector<Xml> children;
    std::string attr(const std::string &k, const std::string &d = "") const;
    Xml *find(const std::string &);
    const Xml *find(const std::string &) const;
    Xml &ensure(const std::string &);
    J attributes() const;
    std::string dump() const;
};
Xml xml(const std::string &, bool fragment = false);
struct Project {
    fs::path file;
    std::string original;
    Xml root;
    explicit Project(const fs::path &);
    std::string serialized(bool bom) const;
    void save(bool dry = false);
    J info() const;
};
struct Session {
    fs::path project;
    std::vector<fs::path> history;
    size_t cursor = 0;
    void select(const fs::path &);
};
struct Context {
    J args;
    Session &session;
    fs::path ide, project;
    bool dry = false;
    fs::path resolve(const std::string &, bool outside = false) const;
    fs::path requireProject() const;
};
J page(const J &, const J &, const std::string &key = "items");
J projectTool(const std::string &, Context &);
J moduleCatalog(const fs::path &ide, bool namesOnly = false);
J libraryTool(const std::string &, Context &);
J assetTool(const std::string &, Context &);
J processTool(const std::string &, Context &);
void stopProcesses();
J inspectPE(const fs::path &);
} // namespace workspace
