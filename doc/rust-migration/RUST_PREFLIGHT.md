# Rust / Windows 迁移预检

**结论：** 本机已实测 Rust x64 MSVC `cdylib` 导出 IDE 所需的四个 C ABI 入口、与 C++ 宿主互传现有 `Data` 布局，并在可选 spike 模式下链接仓库自带的 x64 `XCGUI.lib`。这是工具链与 ABI 边界可行的证据；还不是插件迁移方案的产品验收，也没有用 IDE 加载该 probe。

下文将结论分为 **实测**（本机执行命令或 spike 检查）、**静态推断**（源代码/已记录 ABI 与 Windows ABI 的对应关系）和 **IDE 验收**（必须由真实插件、当前 IDE 实例确认）。probe 的初始化入口故意返回 `FALSE`，不要复制或安装为正式插件。

## 本机工具链：x64 目标已可编译、链接、装载

### 实测

- `rustc -vV`：`rustc 1.96.0 (ac68faa20 2026-05-25)`，host `x86_64-pc-windows-msvc`；`cargo -V`：`cargo 1.96.0`。
- `rustup show`：stable `x86_64-pc-windows-msvc` 为默认工具链；已安装 target `x86_64-pc-windows-msvc` 和 `i686-pc-windows-msvc`。本 ABI 必须用 x64 target，因为 IDE 为 x64。
- Windows 当前 shell 可运行 x64 MSVC，`cl`/`link`/`dumpbin` 为 19.44.35222。IDE 自带 `I:\xcide\data\VC\VC2022\14.41.34120` 中的 x64 MSVC 19.41.34123、Windows SDK 10.0.19041.0 头文件及 x64 UCRT/UM import libraries 也存在。`dll/build.ps1` 显式固定这些 IDE 内构建依赖；spike 同样可用 IDE 自带版本复测，不依赖当前 VS 环境版本。
- `rust/spikes/abi_probe/run.ps1` 完整跑通：Rust probe build → 导出表检查 → C++ host 加载该 probe 并回调 Rust → 开启真实 XCGUI import 的第二份 probe build/link/load → C++ 重复入口的负向链接检查。Rust 链接器通过 `link.exe` 从 IDE MSVC `PATH` 解析，MSVC 与 Rust 共享 `INCLUDE`/`LIB`；在环境路径里直接给含空格 linker 的带引号命令导致 Rust 报 Windows error 123，脚本已避开该调用方式。
- IDE 的 `I:\xcide\data\XC-Module\核心[官方]\炫彩界面库\x64\XCGUI.lib` 可用，456,314 B；仓库已有 `lib/XCGUI.lib` 同大小。`dumpbin /headers lib/XCGUI.lib` 显示 x64 machine `8664`。`XCGUI.lib` 实际是 XCGUI DLL 的 import library，宿主装载测试为 import 配置了 IDE 根目录的 DLL 搜索路径。
- MSVC host 静态断言：`Data` 256 B、align 8、字段偏移 `type=0,id=4,v=8`；`FunSet`/指针/`HWND`/`HMODULE` 为 8 B；`BOOL`/`int` 为 4 B，MSVC Windows `wchar_t` 为 2 B。Rust `repr(C)` probe 对相同字段与大小、对齐、偏移做 const assertion；动态 C++ 回调 roundtrip 通过。
- `dumpbin /exports` 显示四个未修饰的精确名称：`OnExitPlug`、`OnInitPlug`、`OnPlugExit`、`OnPlugInit`。host 用 `GetProcAddress` 取四个函数并检查入口调用、callback function pointer、指针及字段回写；probe init 返回 `FALSE`，不启用产品行为。打开常规 CRT 构建依赖 `VCRUNTIME140.dll`/`api-ms-win-crt-runtime-l1-1-0.dll`。
- `xcgui-link` feature build 加 `-C target-feature=+crt-static` 后仍通过 `XCGUI.lib` 导入链接与 host load；以 `dumpbin /dependents` 检查没有 CRT DLL 依赖。**这是 static CRT 方案的本机链接/加载证据，不等于与 IDE 长期运行的兼容性证明。**
- C++ 负向链接 spike 与 Rust 导出同一入口名并进同一次链接，预期得到 `LNK2005` duplicate-symbol error；脚本要求这个失败作为通过条件。因此同一 DLL 的入口不能在迁移中同时由 C++ 与 Rust 实现。

可重跑命令（无需主 workspace）：

```powershell
cargo build --offline --manifest-path rust/spikes/abi_probe/Cargo.toml --target x86_64-pc-windows-msvc
./rust/spikes/abi_probe/run.ps1
```

默认 cargo build 仅编译独立 probe；第二条脚本显式执行链接、导入解析和负向重名实验。`rust/spikes/abi_probe/target` 是本地忽略的构建产物；脚本不会生成或替换 `plug_xcmcp.dll`，也不写 IDE 插件目录。

## ABI 签名与布局约束

### 静态推断（与现有 C++ ABI 一致）

`src/plugin.cpp` 当前导出的等价 Rust 签名应使用显式 C ABI，避免 Rust 默认调用约定、名字改编或 Windows BOOL 宽度差异：

```rust
use core::ffi::c_void;

#[unsafe(no_mangle)]
pub extern "C" fn OnInitPlug(fun_set: *mut c_void, main: *mut c_void, ver: i32, rsv: i32) -> i32;
#[unsafe(no_mangle)]
pub extern "C" fn OnPlugInit(fun_set: *mut c_void, main: *mut c_void, ver: i32, rsv: i32) -> i32;
#[unsafe(no_mangle)]
pub extern "C" fn OnExitPlug() -> i32;
#[unsafe(no_mangle)]
pub extern "C" fn OnPlugExit() -> i32;
```

x64 Windows 上 `BOOL` 是 32-bit `int`，返回类型以 `i32` 匹配；Rust `bool` 只有 8-bit，**不得**直接作为入口返回值。`HWND` 在此处仅作为 64-bit opaque value 传递，Rust 指针不应解引用或将其误认作 XCGUI handle。`HMODULE` 是 64-bit opaque pointer；在现有代码里 `DllMain` 负责记录 module handle，并不属于四个宿主插件入口。

```rust
#[repr(C)]
pub struct Data {
    pub type_: i32,
    pub id: i32,
    pub v: [*mut c_void; 31],
}
pub type FunSet = unsafe extern "C" fn(*mut Data) -> i32;
```

x64 布局 256 B：两个连续 `i32` 后自然对齐 8-byte 指针数组；`v[0]` 位于 `+8`、`v[30]` 位于 `+248`。C++ `xi::FunSet` 使用默认 x64 Windows calling convention，而 Rust `extern "C"` 在 Windows MSVC x64 匹配这一 ABI；不要在 x64 为它强行标成 32-bit `stdcall`。`Data` 必须稳定存活于每次 callback 全程，不能跨边界传 Rust `String`/`Vec` 或 Rust 分配器拥有的对象。宿主返回的 `wchar_t*` 是 UTF-16 且常为临时存储，须在调用后立即拷贝；Rust `char` 是 Unicode scalar 并非 Windows `wchar_t`。

非常重要的句柄区分：`src/plug_abi.h` 注释明确 `g_hMainFrame` 的 ABI 值是 XCGUI `HWINDOW`，而非 Win32 `HWND`；只有经 `XWnd_GetHWND(HWINDOW)` 才得到用于 Win32 API 的真正 `HWND`。两个都是 opaque pointer-sized value，但语义不同，不能互换。`HMODULE` 也不能和任一窗口句柄混为一谈。

### 需真实 IDE 验收

`doc/abi.md` 记录 IDE 3.3.9 的真实 `OnInitPlug`/`OnPlugInit` 实测入参、初始化时机以及 callback 特征。spike 只能证明 ABI 类型形状与独立 Windows DLL 交互成立；不能证明 IDE 会接受 Rust CRT、初始化顺序、线程/退出处理、依赖 DLL 装载、窗口句柄语义或插件扫描。正式迁移前须在隔离插件文件夹，用真实实现验证两个 init 的生命周期与 host cleanup，分别验证两个 exit 不冲突，且由 IDE 加载器确认 exports、callback、`XCGUI.dll`/CRT 依赖及重复调用行为。保持 `plug_` 文件名前缀和 ABI 文档给出的初始化延迟/宿主准备约束。

## XCGUI.lib、CRT 与符号风险

- **实测链接路径：** spike `build.rs` 从当前 crate 回到仓库根目录，给 rustc 增加 `lib` native search path 并链接 `dylib=XCGUI`；host 的额外 DLL 搜索目录指向 IDE root。它验证 import archive 可被 Rust/MSVC 链接。产品若不再依赖任何 XCGUI API，应移除 feature/link；若依赖则用明确 crate-relative/配置路径，不假设机器固定盘符。
- **实测 runtime 选择：** Rust MSVC 默认产物在本机依赖 UCRT/VCRUNTIME DLL；static CRT feature 下依赖表无 CRT DLL。IDE 的现有 native build 用 `/MT`。建议迁移初始候选用 static CRT 减少 IDE 机器的 VC runtime 前置条件，但让 IDE 运行实测决定接受与否；不要让共享状态跨 C++/Rust CRT allocator 边界（谁分配谁释放）。
- **实测名称冲突：** 若 C++ 和 Rust 两边都定义以上插件入口，同 DLL link 中出现 `LNK2005`；定义必须只有一方持有。迁移过渡时可由 C++ 保留 `DllMain` 并将唯一导出的插件 shim 调 Rust 私有函数，或一次性整体移走 C++ exports，但不能并存两个入口实现。
- **静态推断模块风险：** 仅从 Rust 侧重名 `#[no_mangle]` export 可能由 link-arg/DEF/版本特性改变冲突表现，不能依赖“链接刚好成功”规避重复语义；每个公开符号设唯一 owner，检查最终 `/exports`。`DllMain` 是 Windows loader 入口，不要添加 Rust 同名 `DllMain` 去覆盖现有 C++ 版本；避免在 loader lock 下分配、线程创建或启动服务。
- 当前 workspace native 构建不含 Rust 目标或链接：`dll/build.ps1` 仍用 IDE 内 MSVC 对 `plugin.cpp`、`plug_abi.cpp` 等 C++ 源文件生成当前原生 DLL 并链接仓库 `lib/XCGUI.lib`。预检仅是迁移资料与 spike，不能替代其行为或产物。

## Architecture agent 硬约束

1. 目标限定 `x86_64-pc-windows-msvc`；发布前检查生成 DLL machine 为 AMD64。不要将已安装的 i686 target 误作兼容候选。
2. 只用 `extern "C"`、未改名符号和 `i32` BOOL 入口；依赖 `repr(C)` 明确布局，入口与所有共享 structs 做大小/偏移断言。不得穿越 FFI 边界传 Rust ABI、Rust bool/String/Vec 或跨 CRT 所有权。
3. 四个插件入口各自只能存在一个最终实现；`DllMain` 也只有一个 owner。最终 DLL 必须逐项核对导出名，不能以源码上有导出注解代替 `dumpbin /exports`。
4. 所有窗口/模块句柄按 opaque pointer 处理。`HWINDOW != HWND`（经 `XWnd_GetHWND` 转换并验证），`HMODULE` 也独立；不能根据指针宽度相同而强转调用别的 API。
5. `XCGUI.lib` 是 x64 import library，不是把依赖静态打进插件；若链接 XCGUI imports，必须让 IDE 能找到匹配的 `XCGUI.dll`。产品产物的 CRT runtime 选择与依赖清单必须显式检查。
6. callback 缓冲区和 IDE 临时字符串按借用处理，限定在宿主要求的时间内；需要持有时复制数据，不跨 callback 保留借来的裸指针。
7. 保留 IDE 插件所需 `plug_` 命名和 `doc/abi.md` 记载的时序。ABI spike 的 synthetic handle/callback 只用于类型互通，不能作为真实 IDE 接口正确性的证据。
8. 不把本 spike 输出投放至 IDE，也不把它改名成产品 DLL：入口特意 `FALSE` 拒绝初始化，callback 逻辑只是受控 ABI 测试。
