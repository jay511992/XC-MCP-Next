#include "plug_abi.h"
#include "workspace_internal.hpp"
#include <algorithm>
#include <atomic>
#include <bcrypt.h>
#include <cwctype>
#include <fstream>
#include <set>
#include <shlwapi.h>
#include <xmllite.h>

namespace workspace {
std::wstring wide(const std::string &s) {
    if (s.empty())
        return {};
    int n = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, s.data(), (int)s.size(), nullptr, 0);
    require(n > 0, "Invalid UTF-8 text");
    std::wstring r(n, L'\0');
    MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, s.data(), (int)s.size(), r.data(), n);
    return r;
}
std::string utf8(const std::wstring &s) {
    if (s.empty())
        return {};
    int n = WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, s.data(), (int)s.size(), nullptr, 0, nullptr,
                                nullptr);
    require(n > 0, "Invalid UTF-16 text");
    std::string r(n, '\0');
    WideCharToMultiByte(CP_UTF8, WC_ERR_INVALID_CHARS, s.data(), (int)s.size(), r.data(), n, nullptr,
                        nullptr);
    return r;
}
std::string pathText(const fs::path &p) {
    return utf8(p.wstring());
}
fs::path path(const std::string &s) {
    require(s.find('\0') == std::string::npos, "NUL in path");
    return fs::path(wide(s));
}
fs::path resolved(const fs::path &p) {
    return fs::weakly_canonical(fs::absolute(p)).lexically_normal();
}
fs::path native(const fs::path &p) {
    auto s = resolved(p).wstring();
    if (s.rfind(L"\\\\?\\", 0) == 0)
        return s;
    return s.rfind(L"\\\\", 0) == 0 ? L"\\\\?\\UNC\\" + s.substr(2) : L"\\\\?\\" + s;
}
bool samePath(const fs::path &a, const fs::path &b) {
    return _wcsicmp(resolved(a).c_str(), resolved(b).c_str()) == 0;
}
bool within(const fs::path &p, const fs::path &root) {
    auto a = resolved(p), b = resolved(root);
    auto i = a.begin();
    for (auto j = b.begin(); j != b.end(); ++j, ++i)
        if (i == a.end() || _wcsicmp(i->c_str(), j->c_str()))
            return false;
    return true;
}
std::string lower(std::string s) {
    auto w = wide(s);
    for (auto &c : w)
        c = (wchar_t)towlower(c);
    return utf8(w);
}
std::string read(const fs::path &p, size_t limit) {
    std::ifstream f(native(p), std::ios::binary | std::ios::ate);
    require(!!f, "Cannot read: " + pathText(p));
    auto n = f.tellg();
    require(n >= 0 && (uint64_t)n <= limit, "File exceeds size limit: " + pathText(p));
    std::string s((size_t)n, '\0');
    f.seekg(0);
    if (n)
        require(!!f.read(s.data(), n), "File read failed");
    return s;
}
std::string unique() {
    static std::atomic<unsigned long long> count{0};
    return std::to_string(GetCurrentProcessId()) + "-" + std::to_string(GetTickCount64()) + "-" +
           std::to_string(++count);
}
void write(const fs::path &p, const std::string &data, bool replace) {
    auto temp = p.parent_path() / path(".xcmcp-" + unique() + ".tmp");
    HANDLE h = CreateFileW(native(temp).c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW, FILE_ATTRIBUTE_NORMAL,
                           nullptr);
    require(h != INVALID_HANDLE_VALUE, "Cannot create file: " + pathText(temp));
    DWORD n = 0;
    bool ok = data.size() <= MAXDWORD && WriteFile(h, data.data(), (DWORD)data.size(), &n, nullptr) &&
              n == data.size() && FlushFileBuffers(h);
    CloseHandle(h);
    if (ok)
        ok = !!MoveFileExW(native(temp).c_str(), native(p).c_str(),
                           MOVEFILE_WRITE_THROUGH | (replace ? MOVEFILE_REPLACE_EXISTING : 0));
    if (!ok) {
        DWORD e = GetLastError();
        DeleteFileW(native(temp).c_str());
        throw std::runtime_error("Atomic file write failed (" + std::to_string(e) + "): " + pathText(p));
    }
}
std::string digest(const std::string &s) {
    unsigned char d[32];
    require(s.size() <= MAXDWORD && BCryptHash(BCRYPT_SHA256_ALG_HANDLE, nullptr, 0, (PUCHAR)s.data(),
                                               (ULONG)s.size(), d, 32) >= 0,
            "SHA-256 failed");
    std::string r;
    for (auto b : d) {
        r += "0123456789abcdef"[b >> 4];
        r += "0123456789abcdef"[b & 15];
    }
    return r;
}
fs::path modulePath(HMODULE m) {
    std::wstring s(32768, L'\0');
    DWORD n = GetModuleFileNameW(m, s.data(), (DWORD)s.size());
    require(n && n < s.size(), "Cannot locate executable");
    s.resize(n);
    return s;
}
fs::path hostRoot() {
    return modulePath(nullptr).parent_path();
}
fs::path pluginPath() {
    return modulePath(xi::g_hSelf);
}
std::vector<fs::path> files(const fs::path &root, bool recursive, bool generated) {
    static const std::set<std::string> skip = {".git",    ".svn",    "__pycache__", ".cli-anything", "debug",
                                               "debug64", "release", "release64",   "obj",           "bin"};
    require(fs::is_directory(root), "Directory does not exist: " + pathText(root));
    std::vector<fs::path> out;
    for (fs::recursive_directory_iterator i(root), end; i != end; ++i) {
        DWORD a = GetFileAttributesW(native(i->path()).c_str());
        if (a == INVALID_FILE_ATTRIBUTES || (a & FILE_ATTRIBUTE_REPARSE_POINT)) {
            i.disable_recursion_pending();
            continue;
        }
        if (i->is_directory()) {
            if (!recursive || (!generated && skip.count(lower(pathText(i->path().filename())))))
                i.disable_recursion_pending();
        } else if (i->is_regular_file()) {
            out.push_back(i->path());
            require(out.size() <= 100000, "Directory has too many files");
        }
    }
    std::sort(out.begin(), out.end());
    return out;
}
void copyTree(const fs::path &from, const fs::path &to) {
    require(!within(to, from), "Copy destination is inside source");
    require(!fs::exists(to), "Destination already exists: " + pathText(to));
    auto entries = files(from);
    fs::create_directories(to);
    for (auto &p : entries) {
        auto dest = to / p.lexically_relative(from);
        fs::create_directories(dest.parent_path());
        fs::copy_file(p, dest);
    }
}
void validName(const std::string &s) {
    require(!s.empty() && s != "." && s != ".." && s.back() != '.' && s.back() != ' ' && s.front() != ' ',
            "Invalid Windows filename");
    for (unsigned char c : s)
        require(c >= 32 && std::string("<>:\"/\\|?*").find(c) == std::string::npos,
                "Invalid Windows filename");
    auto base = lower(s.substr(0, s.find('.')));
    require(base != "con" && base != "prn" && base != "aux" && base != "nul" &&
                !(base.size() == 4 && (base.substr(0, 3) == "com" || base.substr(0, 3) == "lpt") &&
                  base[3] >= '1' && base[3] <= '9'),
            "Reserved Windows filename");
}
J parseJson(const std::string &s) {
    J r;
    std::string e;
    require(js::parse(s, r, &e), "Invalid JSON: " + e);
    return r;
}
Text decode(const std::string &s) {
    Text r;
    size_t start = 0;
    if (s.compare(0, 3, "\xef\xbb\xbf") == 0) {
        r.bom = true;
        start = 3;
    }
    if (s.size() >= 2 && ((unsigned char)s[0] == 255 && (unsigned char)s[1] == 254 ||
                          (unsigned char)s[0] == 254 && (unsigned char)s[1] == 255)) {
        require(s.size() % 2 == 0, "Truncated UTF-16 file");
        bool le = (unsigned char)s[0] == 255;
        r.encoding = le ? "utf-16-le" : "utf-16-be";
        r.bom = true;
        std::wstring w;
        for (size_t i = 2; i < s.size(); i += 2)
            w.push_back((wchar_t)(le ? ((unsigned char)s[i] | (unsigned char)s[i + 1] << 8)
                                     : ((unsigned char)s[i] << 8 | (unsigned char)s[i + 1])));
        r.text = utf8(w);
    } else {
        r.text = s.substr(start);
        if (!r.text.empty() && !MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, r.text.data(),
                                                    (int)r.text.size(), nullptr, 0)) {
            require(!r.bom, "Invalid UTF-8 file");
            int n = MultiByteToWideChar(54936, MB_ERR_INVALID_CHARS, s.data(), (int)s.size(), nullptr, 0);
            require(n > 0, "Unsupported text encoding");
            std::wstring w(n, L'\0');
            MultiByteToWideChar(54936, MB_ERR_INVALID_CHARS, s.data(), (int)s.size(), w.data(), n);
            r.text = utf8(w);
            r.encoding = "gb18030";
        }
    }
    require(r.text.find('\0') == std::string::npos, "Binary file is not text");
    r.crlf = r.text.find("\r\n") != std::string::npos;
    return r;
}
std::string encode(const std::string &s, const Text &format) {
    std::string t;
    for (size_t i = 0; i < s.size(); ++i) {
        char c = s[i];
        if (c == '\r') {
            if (i + 1 < s.size() && s[i + 1] == '\n')
                ++i;
            c = '\n';
        }
        if (c == '\n' && format.crlf)
            t += '\r';
        t += c;
    }
    if (format.encoding == "utf-8") {
        wide(t);
        return (format.bom ? "\xef\xbb\xbf" : "") + t;
    }
    auto w = wide(t);
    std::string out;
    if (format.encoding == "gb18030") {
        int n = WideCharToMultiByte(54936, 0, w.data(), (int)w.size(), nullptr, 0, nullptr, nullptr);
        require(n || w.empty(), "GB18030 encoding failed");
        out.resize(n);
        WideCharToMultiByte(54936, 0, w.data(), (int)w.size(), out.data(), n, nullptr, nullptr);
        return out;
    }
    bool le = format.encoding == "utf-16-le";
    if (format.bom)
        out = le ? "\xff\xfe" : "\xfe\xff";
    for (auto c : w) {
        out += (char)(le ? c & 255 : c >> 8);
        out += (char)(le ? c >> 8 : c & 255);
    }
    return out;
}
std::string Xml::attr(const std::string &k, const std::string &d) const {
    auto i = attrs.find(k);
    return i == attrs.end() ? d : i->second;
}
Xml *Xml::find(const std::string &k) {
    for (auto &c : children)
        if (c.tag == k)
            return &c;
    return nullptr;
}
const Xml *Xml::find(const std::string &k) const {
    for (auto &c : children)
        if (c.tag == k)
            return &c;
    return nullptr;
}
Xml &Xml::ensure(const std::string &k) {
    if (auto p = find(k))
        return *p;
    children.push_back(Xml{k});
    return children.back();
}
J Xml::attributes() const {
    J r = object();
    for (auto &p : attrs)
        r.set(p.first, p.second);
    return r;
}
std::string escapeXml(const std::string &s) {
    std::string r;
    for (char c : s) {
        switch (c) {
        case '&':
            r += "&amp;";
            break;
        case '<':
            r += "&lt;";
            break;
        case '>':
            r += "&gt;";
            break;
        case '"':
            r += "&quot;";
            break;
        case '\r':
            r += "&#13;";
            break;
        case '\n':
            r += "&#10;";
            break;
        case '\t':
            r += "&#9;";
            break;
        default:
            r += c;
        }
    }
    return r;
}
std::string Xml::dump() const {
    std::string r = "<" + tag;
    for (auto &a : attrs)
        r += " " + a.first + "=\"" + escapeXml(a.second) + "\"";
    if (children.empty() && text.empty())
        return r + "/>";
    r += '>';
    r += escapeXml(text);
    for (auto &c : children)
        r += c.dump();
    return r + "</" + tag + ">";
}
Xml xml(const std::string &bytes, bool fragment) {
    auto s = decode(bytes).text;
    if (s.rfind("<?xml", 0) == 0) {
        auto end = s.find("?>");
        require(end != std::string::npos, "Invalid XML declaration");
        s.erase(0, end + 2);
    }
    if (fragment)
        s = "<xcmcp_fragment>" + s + "</xcmcp_fragment>";
    IStream *stream = SHCreateMemStream((const BYTE *)s.data(), (UINT)s.size());
    require(stream != nullptr, "Cannot create XML stream");
    IXmlReader *reader = nullptr;
    HRESULT hr = CreateXmlReader(__uuidof(IXmlReader), (void **)&reader, nullptr);
    if (FAILED(hr)) {
        stream->Release();
        throw std::runtime_error("Cannot create XML reader");
    }
    Xml root;
    std::vector<Xml *> stack;
    try {
        require(SUCCEEDED(reader->SetProperty(XmlReaderProperty_DtdProcessing, DtdProcessing_Prohibit)),
                "Cannot disable XML DTD");
        reader->SetProperty(XmlReaderProperty_MaxElementDepth, 128);
        require(SUCCEEDED(reader->SetInput(stream)), "Cannot set XML input");
        XmlNodeType type;
        while ((hr = reader->Read(&type)) == S_OK) {
            const wchar_t *val = nullptr;
            UINT n = 0;
            if (type == XmlNodeType_Element) {
                reader->GetQualifiedName(&val, &n);
                Xml node;
                node.tag = utf8(std::wstring(val, n));
                bool empty = reader->IsEmptyElement();
                if (reader->MoveToFirstAttribute() == S_OK)
                    do {
                        reader->GetQualifiedName(&val, &n);
                        auto key = utf8(std::wstring(val, n));
                        reader->GetValue(&val, &n);
                        node.attrs[key] = utf8(std::wstring(val, n));
                    } while (reader->MoveToNextAttribute() == S_OK);
                reader->MoveToElement();
                Xml *added;
                if (stack.empty()) {
                    require(root.tag.empty(), "Multiple XML roots");
                    root = std::move(node);
                    added = &root;
                } else {
                    stack.back()->children.push_back(std::move(node));
                    added = &stack.back()->children.back();
                }
                if (!empty)
                    stack.push_back(added);
            } else if (type == XmlNodeType_EndElement) {
                require(!stack.empty(), "Invalid XML nesting");
                stack.pop_back();
            } else if ((type == XmlNodeType_Text || type == XmlNodeType_CDATA) && !stack.empty()) {
                reader->GetValue(&val, &n);
                stack.back()->text += utf8(std::wstring(val, n));
            }
        }
        require(hr == S_FALSE && !root.tag.empty() && stack.empty(),
                "Malformed XML (" + std::to_string((unsigned long)hr) + ")");
    } catch (...) {
        reader->Release();
        stream->Release();
        throw;
    }
    reader->Release();
    stream->Release();
    return root;
}
Project::Project(const fs::path &p) : file(resolved(p)), original(read(file)), root(xml(original)) {
    require(lower(pathText(file.extension())) == ".xcproj" && root.tag == "project",
            "Invalid native project: " + pathText(file));
}
std::string Project::serialized(bool bom) const {
    std::string bytes = bom ? "\xef\xbb\xbf" : "";
    bytes += "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n" + root.dump();
    require(bytes.size() <= kFileSizeLimit, "Project exceeds size limit");
    xml(bytes);
    return bytes;
}
void Project::save(bool dry) {
    auto bytes = serialized(true);
    if (dry)
        return;
    struct Lock {
        HANDLE handle;
        bool acquired = false;
        ~Lock() {
            if (acquired)
                ReleaseMutex(handle);
            if (handle)
                CloseHandle(handle);
        }
    };
    auto name = wide("Local\\XC-MCP-project-" + digest(lower(pathText(file))));
    Lock lock{CreateMutexW(nullptr, FALSE, name.c_str())};
    require(lock.handle, "Cannot create project write lock");
    auto waited = WaitForSingleObject(lock.handle, 15000);
    lock.acquired = waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED;
    require(lock.acquired, "Project write lock timed out");
    require(read(file) == original, "Project changed externally; reread before retrying");
    write(file, bytes);
    original = std::move(bytes);
}
J Project::info() const {
    J r = object();
    r.set("project_file", pathText(file));
    r.set("directory", pathText(file.parent_path()));
    r.set("name", root.attr("name", pathText(file.stem())));
    auto vc = root.find("vc");
    for (auto k : {"config", "platform", "moduleLib"})
        r.set(std::string(k) == "config"      ? "configuration"
              : std::string(k) == "moduleLib" ? "module_library"
                                              : k,
              vc ? J(vc->attr(k)) : J());
    for (auto pair : {std::make_pair("modules", "modules"), std::make_pair("codeExpand", "files")}) {
        J a = array();
        auto b = root.find(pair.first);
        if (!b && std::string(pair.first) == "codeExpand")
            b = root.find("files");
        if (b)
            for (auto &c : b->children)
                if (c.tag == "item")
                    a.push(c.attributes());
        r.set(pair.second, a);
    }
    J entries = array();
    for (auto &p : files(file.parent_path(), false))
        if (lower(pathText(p.extension())) == ".xc")
            entries.push(J(pathText(p.filename())));
    r.set("entrypoints", entries);
    return r;
}
void Session::select(const fs::path &p) {
    if (!project.empty() && samePath(project, p))
        return;
    history.resize(cursor);
    history.push_back(p);
    cursor = history.size();
    project = p;
}
fs::path Context::requireProject() const {
    require(!project.empty(), "No project selected for this workspace_session");
    return project;
}
fs::path Context::resolve(const std::string &s, bool outside) const {
    auto p = path(s);
    if (p.is_relative())
        p = (project.empty() ? ide : project.parent_path()) / p;
    p = resolved(p);
    require(outside || within(p, ide) || (!project.empty() && within(p, project.parent_path())),
            "Path is outside the project and IDE; allow_outside_project is required");
    return p;
}
J page(const J &items, const J &args, const std::string &key) {
    J filtered = array();
    auto q = lower(str(args, "query"));
    for (auto &i : items.items())
        if (q.empty() || lower(i.dump()).find(q) != std::string::npos)
            filtered.push(i);
    int offset = number(args, "offset"), limit = number(args, "limit", 100);
    J result = object(), slice = array();
    for (size_t i = (size_t)offset; i < filtered.items().size() && slice.items().size() < (size_t)limit; ++i)
        slice.push(filtered.items()[i]);
    result.set("total", (int)filtered.items().size());
    result.set("count", (int)slice.items().size());
    result.set("offset", offset);
    result.set(key, slice);
    return result;
}
} // namespace workspace
