// Negative link probe: these names already belong to the Rust cdylib.
extern "C" __declspec(dllexport) int OnInitPlug(void*, void*, int, int) { return 0; }
extern "C" __declspec(dllexport) int OnPlugInit(void*, void*, int, int) { return 0; }
extern "C" __declspec(dllexport) int OnExitPlug() { return 1; }
extern "C" __declspec(dllexport) int OnPlugExit() { return 1; }
