using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;

public static class XcmcpLoaderHarness
{
    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate int Init(IntPtr mainHwnd, uint fault);

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate int Exit();

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate void SetFault(uint fault);

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate int DispatchOwnedCallback();

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate int DispatcherAlive();

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    private delegate ulong Counter();

    [StructLayout(LayoutKind.Sequential)]
    private struct Point
    {
        public int x;
        public int y;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Message
    {
        public IntPtr hwnd;
        public uint message;
        public UIntPtr wParam;
        public IntPtr lParam;
        public uint time;
        public Point point;
        public uint privateData;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr LoadLibraryW(string path);

    [DllImport("kernel32.dll", CharSet = CharSet.Ansi, ExactSpelling = true, SetLastError = true)]
    private static extern IntPtr GetProcAddress(IntPtr module, string name);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern int FreeLibrary(IntPtr module);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, EntryPoint = "GetModuleHandleW")]
    private static extern IntPtr GetModuleHandleW(string moduleName);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    private static extern IntPtr GetModuleHandleW(IntPtr moduleName);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern IntPtr CreateWindowExW(
        uint extendedStyle,
        string className,
        string windowName,
        uint style,
        int x,
        int y,
        int width,
        int height,
        IntPtr parent,
        IntPtr menu,
        IntPtr instance,
        IntPtr parameter);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern int DestroyWindow(IntPtr window);

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern int PeekMessageW(
        out Message message,
        IntPtr window,
        uint minimum,
        uint maximum,
        uint remove);

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern int TranslateMessage(ref Message message);

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern IntPtr DispatchMessageW(ref Message message);

    public static void Run(string sourceDll)
    {
        if (IntPtr.Size != 8)
        {
            throw new InvalidOperationException("The loaded-DLL harness requires x64 Windows.");
        }

        string casesDirectory = Path.Combine(Path.GetDirectoryName(sourceDll), "loader-cases");
        Directory.CreateDirectory(casesDirectory);
        IntPtr mainWindow = CreateWindowExW(
            0,
            "STATIC",
            "isolated Rust plugin loader harness",
            0,
            0,
            0,
            1,
            1,
            IntPtr.Zero,
            IntPtr.Zero,
            GetModuleHandleW(IntPtr.Zero),
            IntPtr.Zero);
        Require(mainWindow != IntPtr.Zero, "CreateWindowExW failed for the harness HWND.");

        try
        {
            RunPreAcquisitionFailure(sourceDll, casesDirectory, mainWindow);
            RunCleanInitCase(sourceDll, casesDirectory, mainWindow, "init_panic", 1);
            RunCleanInitCase(sourceDll, casesDirectory, mainWindow, "init_failure", 2);
            RunFailedInitCase(sourceDll, casesDirectory, mainWindow, "init_failure_teardown_failure", 3);
            RunFailedInitCase(sourceDll, casesDirectory, mainWindow, "init_panic_teardown_panic", 4);
            RunSuccessfulExit(sourceDll, casesDirectory, mainWindow);
            RunOffThreadExit(sourceDll, casesDirectory, mainWindow);
            RunShutdownPanicRetry(sourceDll, casesDirectory, mainWindow);
        }
        finally
        {
            DestroyWindow(mainWindow);
        }
    }

    private static void RunPreAcquisitionFailure(
        string sourceDll,
        string casesDirectory,
        IntPtr mainWindow)
    {
        const string name = "plug_xcmcp_pre_acquisition_failure.dll";
        IntPtr module = LoadCase(sourceDll, casesDirectory, name);
        Require(Resolve<Init>(module, "xcmcp_loader_test_init")(mainWindow, 5) == 0,
            "pre-acquisition failure should return initialization failure.");
        Require(Resolve<Counter>(module, "xcmcp_loader_test_build_calls")() == 0,
            "runtime builder ran without an owned module reference.");
        Require(Resolve<DispatcherAlive>(module, "xcmcp_loader_test_dispatcher_alive")() == 0,
            "pre-acquisition failure left a live dispatcher.");
        Require(FreeLibrary(module) != 0, "pre-acquisition failure FreeLibrary failed.");
        Require(GetModuleHandleW(name) == IntPtr.Zero,
            "pre-acquisition failure left the module loaded after clean rollback.");
        Console.WriteLine("pre-acquisition failure: lease acquisition failed before dispatcher creation and FreeLibrary unloaded the DLL safely.");
    }

    private static void RunCleanInitCase(
        string sourceDll,
        string casesDirectory,
        IntPtr mainWindow,
        string caseName,
        uint fault)
    {
        string name = "plug_xcmcp_" + caseName + ".dll";
        IntPtr module = LoadCase(sourceDll, casesDirectory, name);
        int initialized = Resolve<Init>(module, "xcmcp_loader_test_init")(mainWindow, fault);
        Require(initialized == 0, caseName + " should return initialization failure.");
        Require(Resolve<Counter>(module, "xcmcp_loader_test_build_calls")() == 1,
            caseName + " did not reach the runtime builder.");
        Require(FreeLibrary(module) != 0, caseName + " FreeLibrary failed.");
        Require(GetModuleHandleW(name) == IntPtr.Zero, caseName + " left the module loaded after clean rollback.");
        Console.WriteLine(caseName + ": dispatcher was created, cleanup completed, and FreeLibrary unloaded the DLL.");
    }

    private static void RunFailedInitCase(
        string sourceDll,
        string casesDirectory,
        IntPtr mainWindow,
        string caseName,
        uint fault)
    {
        string name = "plug_xcmcp_" + caseName + ".dll";
        IntPtr module = LoadCase(sourceDll, casesDirectory, name);
        Require(Resolve<Init>(module, "xcmcp_loader_test_init")(mainWindow, fault) == 0,
            caseName + " should return initialization failure.");
        Require(FreeLibrary(module) != 0, caseName + " loader FreeLibrary failed.");
        Require(GetModuleHandleW(name) != IntPtr.Zero, caseName + " did not retain the failed-init DLL.");
        AssertOwnedDispatcherWorks(module, "failed init " + caseName);
        Require(Resolve<Exit>(module, "OnPlugExit")() == 1,
            caseName + " could not retry cleanup with its retained resources.");
        AssertRetryCompleted(module, name);
        Console.WriteLine(caseName + ": the DLL lease and owned callback survived FreeLibrary, then owner-thread retry cleaned up.");
    }

    private static void RunSuccessfulExit(string sourceDll, string casesDirectory, IntPtr mainWindow)
    {
        const string name = "plug_xcmcp_successful_exit.dll";
        IntPtr module = LoadCase(sourceDll, casesDirectory, name);
        Require(Resolve<Init>(module, "xcmcp_loader_test_init")(mainWindow, 0) == 1,
            "successful-exit initialization failed.");
        Require(Resolve<Counter>(module, "xcmcp_loader_test_build_calls")() == 1,
            "successful initialization should run the builder exactly once.");
        Require(Resolve<Exit>(module, "OnPlugExit")() == 1,
            "owner-thread exit should finish dispatcher cleanup successfully.");
        Require(FreeLibrary(module) != 0, "successful-exit FreeLibrary failed.");
        Require(GetModuleHandleW(name) == IntPtr.Zero,
            "successful owner-thread cleanup should allow normal module unload.");
        Console.WriteLine("successful exit: owner-thread cleanup completed and FreeLibrary unloaded the DLL.");
    }

    private static void RunOffThreadExit(string sourceDll, string casesDirectory, IntPtr mainWindow)
    {
        const string name = "plug_xcmcp_off_thread_exit.dll";
        IntPtr module = LoadCase(sourceDll, casesDirectory, name);
        Require(Resolve<Init>(module, "xcmcp_loader_test_init")(mainWindow, 0) == 1,
            "off-thread-exit initialization failed.");
        Exit exit = Resolve<Exit>(module, "OnPlugExit");
        int exitResult = -1;
        Thread exitThread = new Thread(delegate() { exitResult = exit(); });
        exitThread.Start();
        exitThread.Join();
        Require(exitResult == 0, "off-thread exit should fail closed.");
        Require(FreeLibrary(module) != 0, "off-thread-exit FreeLibrary failed.");
        Require(GetModuleHandleW(name) != IntPtr.Zero, "off-thread exit did not retain the DLL.");
        AssertOwnedDispatcherWorks(module, "off-thread exit");
        Require(exit() == 1,
            "owner-thread retry failed after off-thread exit.");
        AssertRetryCompleted(module, name);
        Console.WriteLine("off-thread exit: loader FreeLibrary released its reference; the retained DLL and owned dispatcher callback remained callable until owner-thread retry.");
    }

    private static void RunShutdownPanicRetry(string sourceDll, string casesDirectory, IntPtr mainWindow)
    {
        const string name = "plug_xcmcp_shutdown_panic.dll";
        IntPtr module = LoadCase(sourceDll, casesDirectory, name);
        Require(Resolve<Init>(module, "xcmcp_loader_test_init")(mainWindow, 0) == 1,
            "shutdown-panic initialization failed.");
        Resolve<SetFault>(module, "xcmcp_loader_test_set_shutdown_fault")(1);
        Require(Resolve<Exit>(module, "OnPlugExit")() == 0,
            "panicking dispatcher shutdown should fail closed.");
        Require(FreeLibrary(module) != 0, "shutdown-panic FreeLibrary failed.");
        Require(GetModuleHandleW(name) != IntPtr.Zero,
            "shutdown panic did not retain the DLL after removing resources from the manager.");
        AssertOwnedDispatcherWorks(module, "shutdown panic");
        Require(Resolve<Exit>(module, "OnPlugExit")() == 1,
            "shutdown-panic resources were not retained for owner-thread retry.");
        AssertRetryCompleted(module, name);
        Console.WriteLine("shutdown panic: RuntimeResources remained owned after manager removal, the DLL's window callback and owned dispatcher stayed callable after FreeLibrary, and owner-thread retry completed cleanup.");
    }

    private static void AssertRetryCompleted(IntPtr module, string name)
    {
        Require(GetModuleHandleW(name) == module,
            name + " released its last reference inside the retry callback.");
        Require(Resolve<DispatcherAlive>(module, "xcmcp_loader_test_dispatcher_alive")() == 0,
            name + " retained its dispatcher after owner-thread cleanup.");
    }

    private static void AssertOwnedDispatcherWorks(IntPtr module, string scenario)
    {
        Require(Resolve<DispatcherAlive>(module, "xcmcp_loader_test_dispatcher_alive")() == 1,
            scenario + " lost its owned dispatcher window/WndProc callback.");
        Counter getCalls = Resolve<Counter>(module, "xcmcp_loader_test_callback_calls");
        ulong callsBefore = getCalls();
        DispatchOwnedCallback callback =
            Resolve<DispatchOwnedCallback>(module, "xcmcp_loader_test_dispatch_owned_callback");
        int result = -1;
        int dispatchedMessages = 0;
        using (ManualResetEvent completed = new ManualResetEvent(false))
        {
            Thread callbackThread = new Thread(delegate()
            {
                result = callback();
                completed.Set();
            });
            callbackThread.Start();
            while (!completed.WaitOne(0))
            {
                Message message;
                while (PeekMessageW(out message, IntPtr.Zero, 0, 0, 1) != 0)
                {
                    TranslateMessage(ref message);
                    DispatchMessageW(ref message);
                    dispatchedMessages++;
                }
                completed.WaitOne(10);
            }
            callbackThread.Join();
        }
        ulong callsAfter = getCalls();
        Require(result == 1,
            scenario + " lost its retained DLL-owned dispatcher/callback (result=" + result +
                ", messages=" + dispatchedMessages + ", callback calls=" + callsBefore +
                "->" + callsAfter + ").");
        Require(callsAfter == callsBefore + 1,
            scenario + " did not run the callback implemented inside the retained DLL.");
    }

    private static IntPtr LoadCase(string sourceDll, string casesDirectory, string name)
    {
        string path = Path.Combine(casesDirectory, name);
        File.Copy(sourceDll, path, true);
        IntPtr module = LoadLibraryW(path);
        Require(module != IntPtr.Zero, "LoadLibraryW failed for " + path + ".");
        return module;
    }

    private static T Resolve<T>(IntPtr module, string symbol) where T : class
    {
        IntPtr address = GetProcAddress(module, symbol);
        Require(address != IntPtr.Zero, "GetProcAddress failed for " + symbol + ".");
        return Marshal.GetDelegateForFunctionPointer(address, typeof(T)) as T;
    }

    private static void Require(bool condition, string message)
    {
        if (!condition)
        {
            throw new InvalidOperationException(message);
        }
    }
}
