using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

public sealed class LiveBatchJob : IDisposable {
    [StructLayout(LayoutKind.Sequential)]
    struct BasicLimits {
        public long PerProcessTime, PerJobTime;
        public uint Flags;
        public UIntPtr MinWorkingSet, MaxWorkingSet;
        public uint ActiveProcesses;
        public UIntPtr Affinity;
        public uint Priority, SchedulingClass;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct Limits {
        public BasicLimits Basic;
        public ulong ReadOps, WriteOps, OtherOps, ReadBytes, WriteBytes, OtherBytes;
        public UIntPtr ProcessMemory, JobMemory, PeakProcessMemory, PeakJobMemory;
    }
    [DllImport("kernel32.dll", SetLastError=true)] static extern IntPtr CreateJobObject(IntPtr attributes, string name);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool SetInformationJobObject(IntPtr job, int kind, ref Limits limits, int length);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool CloseHandle(IntPtr handle);
    IntPtr handle;

    public LiveBatchJob() {
        handle = CreateJobObject(IntPtr.Zero, null);
        if (handle == IntPtr.Zero) throw new Win32Exception();
        var limits = new Limits();
        limits.Basic.Flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        if (!SetInformationJobObject(handle, 9, ref limits, Marshal.SizeOf(typeof(Limits)))) {
            var error = new Win32Exception();
            Dispose();
            throw error;
        }
    }
    public void Add(IntPtr process) {
        if (!AssignProcessToJobObject(handle, process)) throw new Win32Exception();
    }
    public void Dispose() {
        if (handle == IntPtr.Zero) return;
        CloseHandle(handle);
        handle = IntPtr.Zero;
    }
}

public static class LiveBatchThread {
    const uint QueryInformation = 0x0040;
    const uint QueryLimitedInformation = 0x0800;
    const int Win32StartAddress = 9; // ThreadQuerySetWin32StartAddress

    [DllImport("kernel32.dll", SetLastError=true)]
    static extern SafeWaitHandle OpenThread(uint access, bool inherit, uint threadId);
    [DllImport("kernel32.dll")] static extern uint GetProcessIdOfThread(SafeWaitHandle thread);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool GetThreadTimes(SafeWaitHandle thread, out long created, out long exited, out long kernel, out long user);
    [DllImport("ntdll.dll")]
    static extern int NtQueryInformationThread(SafeWaitHandle thread, int kind, out IntPtr address, int size, IntPtr returned);

    public sealed class Sample {
        public long Created, Kernel, User;
        public ulong StartAddress;
        public string Error;
    }

    public static Sample Read(uint processId, uint threadId) {
        using (var handle = OpenThread(QueryInformation, false, threadId)) {
            if (!handle.IsInvalid) return Read(handle, processId, true);
        }
        // A limited-query handle may still provide CPU counters when the address is inaccessible.
        using (var handle = OpenThread(QueryLimitedInformation, false, threadId)) {
            if (handle.IsInvalid) return new Sample { Error = "OpenThread=" + Marshal.GetLastWin32Error() };
            return Read(handle, processId, false);
        }
    }

    static Sample Read(SafeWaitHandle handle, uint processId, bool queryAddress) {
        var sample = new Sample();
        if (GetProcessIdOfThread(handle) != processId) {
            sample.Error = "Thread owner unavailable or changed";
            return sample;
        }
        long exited;
        if (!GetThreadTimes(handle, out sample.Created, out exited, out sample.Kernel, out sample.User)) {
            return new Sample { Error = "GetThreadTimes=" + Marshal.GetLastWin32Error() };
        }
        if (!queryAddress) {
            sample.Error = "Only limited thread query access";
            return sample;
        }
        try {
            IntPtr address;
            int status = NtQueryInformationThread(handle, Win32StartAddress, out address, IntPtr.Size, IntPtr.Zero);
            if (status >= 0) sample.StartAddress = unchecked((ulong)address.ToInt64());
            else sample.Error = "NtQueryInformationThread=0x" + status.ToString("X8");
        } catch (EntryPointNotFoundException) {
            sample.Error = "NtQueryInformationThread unavailable";
        }
        return sample;
    }
}

public static class LiveBatchTree {
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern SafeFileHandle CreateFile(string path, uint access, uint share, IntPtr attrs,
        uint disposition, uint flags, IntPtr template);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern uint GetFinalPathNameByHandle(SafeFileHandle handle, StringBuilder path, uint size, uint flags);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool GetFileInformationByHandleEx(SafeFileHandle handle, int kind, out AttributeTag data, uint size);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool SetFileInformationByHandle(SafeFileHandle handle, int kind, ref int delete, uint size);
    [StructLayout(LayoutKind.Sequential)]
    struct AttributeTag { public uint Attributes, ReparseTag; }
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool MoveFileEx(string from, string to, uint flags);

    // Put `from` in the place of `to`, atomically, replacing it if it exists.
    // File.Replace is not used: ReplaceFile also carries the old file's security descriptor
    // over, which needs WRITE_DAC. A limited worker in the protected batch root has Modify
    // only, and its owner rights are cut down to read, so ReplaceFile is denied there. A
    // rename needs no more than the delete and write access Modify gives.
    public static void ReplaceFile(string from, string to) {
        // MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
        if (!MoveFileEx(Extended(from), Extended(to), 0x1 | 0x8)) throw new Win32Exception();
    }

    // Vendored crate trees exceed MAX_PATH under %TEMP%; use extended-length paths.
    static string Extended(string path) {
        if (path.StartsWith(@"\\?\")) return path;
        string full = Path.GetFullPath(path);
        return full.StartsWith(@"\\") ? @"\\?\UNC\" + full.Substring(2) : @"\\?\" + full;
    }

    public static string CanonicalDirectory(string path) {
        const uint ShareAll = 7, OpenExisting = 3, OpenDirectory = 0x02000000;
        using (var handle = CreateFile(Extended(path), 0, ShareAll, IntPtr.Zero, OpenExisting, OpenDirectory, IntPtr.Zero)) {
            if (handle.IsInvalid) throw new Win32Exception();
            var result = new StringBuilder(32768);
            uint length = GetFinalPathNameByHandle(handle, result, (uint)result.Capacity, 0);
            if (length == 0) throw new Win32Exception();
            if (length >= (uint)result.Capacity) throw new PathTooLongException();
            return result.ToString();
        }
    }

    public static void Remove(string path) {
        RemoveTree(Extended(path));
    }

    static void RemoveTree(string path) {
        // Hold each ancestor open without FILE_SHARE_DELETE while descending.
        // The final component is always opened as a link, never followed.
        const uint DeleteAndReadAttributes = 0x10080, ShareRead = 1;
        const uint OpenExisting = 3, OpenDirectoryOrLink = 0x02200000;
        using (var handle = CreateFile(path, DeleteAndReadAttributes, ShareRead, IntPtr.Zero,
            OpenExisting, OpenDirectoryOrLink, IntPtr.Zero)) {
            if (handle.IsInvalid) throw new Win32Exception();
            AttributeTag info;
            if (!GetFileInformationByHandleEx(handle, 9, out info, 8)) throw new Win32Exception();
            if ((info.Attributes & 0x400) != 0) throw new IOException("Retained reparse point: " + path);
            if ((info.Attributes & 0x10) != 0)
                foreach (var child in Directory.EnumerateFileSystemEntries(path)) RemoveTree(child);
            int delete = 1;
            if (!SetFileInformationByHandle(handle, 4, ref delete, 4)) throw new Win32Exception();
        }
    }

    public static FileStream ReadFile(string root, string relative) {
        return ReadFile(root, relative.Split('\\'), 0);
    }

    public static void RemoveFile(string directory, string relative) {
        RemoveFile(directory, relative.Split('\\'), 0);
    }

    static void RemoveFile(string directory, string[] parts, int index) {
        string leaf = parts[index];
        if (leaf.Length == 0 || leaf == "." || leaf == ".." || leaf.IndexOfAny(new[]{':', '/'}) >= 0)
            throw new IOException("Invalid cleanup component");
        const uint ReadAttributes = 0x80, DeleteAndReadAttributes = 0x10080;
        using (var parent = CreateFile(directory, ReadAttributes, 1, IntPtr.Zero, 3, 0x02200000, IntPtr.Zero)) {
            if (parent.IsInvalid) throw new Win32Exception();
            AttributeTag info;
            if (!GetFileInformationByHandleEx(parent, 9, out info, 8)) throw new Win32Exception();
            if ((info.Attributes & 0x410) != 0x10) throw new IOException("Expected a plain directory");
            string child = Path.Combine(directory, leaf);
            if (index + 1 < parts.Length) {
                RemoveFile(child, parts, index + 1);
                return;
            }
            using (var file = CreateFile(child, DeleteAndReadAttributes, 1, IntPtr.Zero, 3, 0x02200000, IntPtr.Zero)) {
                if (file.IsInvalid) {
                    int error = Marshal.GetLastWin32Error();
                    if (error == 2) return;
                    throw new Win32Exception(error);
                }
                if (!GetFileInformationByHandleEx(file, 9, out info, 8)) throw new Win32Exception();
                if ((info.Attributes & 0x410) != 0) throw new IOException("Expected a plain file");
                int delete = 1;
                if (!SetFileInformationByHandle(file, 4, ref delete, 4)) throw new Win32Exception();
            }
        }
    }

    static FileStream ReadFile(string path, string[] parts, int index) {
        bool leaf = index == parts.Length;
        using (var handle = CreateFile(path, leaf ? 0x80000000u : 0x80u, 1, IntPtr.Zero, 3, 0x02200000, IntPtr.Zero)) {
            if (handle.IsInvalid) throw new Win32Exception();
            AttributeTag info;
            if (!GetFileInformationByHandleEx(handle, 9, out info, 8)) throw new Win32Exception();
            if ((info.Attributes & 0x400) != 0 || ((info.Attributes & 0x10) == 0) != leaf)
                throw new IOException("Unexpected file or reparse point: " + path);
            if (!leaf) {
                string part = parts[index];
                if (part.Length == 0 || part == "." || part == ".." || part.IndexOfAny(new[]{':', '/'}) >= 0)
                    throw new IOException("Invalid relative path");
                return ReadFile(Path.Combine(path, part), parts, index + 1);
            }
            // Transfer the handle to the stream. The share mode remains in force.
            var streamHandle = new SafeFileHandle(handle.DangerousGetHandle(), true);
            handle.SetHandleAsInvalid();
            try { return new FileStream(streamHandle, FileAccess.Read); }
            catch { streamHandle.Dispose(); throw; }
        }
    }
}

public static class LiveBatchArguments {
    [DllImport("shell32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern IntPtr CommandLineToArgvW(string commandLine, out int count);
    [DllImport("kernel32.dll")] static extern IntPtr LocalFree(IntPtr memory);

    public static string[] Parse(string commandLine) {
        int count;
        IntPtr arguments = CommandLineToArgvW(commandLine, out count);
        if (arguments == IntPtr.Zero) throw new Win32Exception();
        try {
            var result = new string[count];
            for (int i = 0; i < count; i++)
                result[i] = Marshal.PtrToStringUni(Marshal.ReadIntPtr(arguments, i * IntPtr.Size));
            return result;
        } finally { LocalFree(arguments); }
    }
}

public static class LiveBatchDesktop {
    [StructLayout(LayoutKind.Sequential)]
    public struct Point { public int X, Y; }
    [DllImport("user32.dll", SetLastError=true)] static extern bool GetPhysicalCursorPos(out Point point);
    [DllImport("user32.dll", SetLastError=true)] static extern bool SetPhysicalCursorPos(int x, int y);
    [DllImport("user32.dll", SetLastError=true)] static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
    [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);
    [DllImport("kernel32.dll")] static extern uint SetThreadExecutionState(uint flags);
    [StructLayout(LayoutKind.Sequential)]
    struct PowerStatus {
        public byte ACLineStatus, BatteryFlag, BatteryLifePercent, SystemStatusFlag;
        public uint BatteryLifeTime, BatteryFullLifeTime;
    }
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool GetSystemPowerStatus(out PowerStatus status);
    [DllImport("user32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool GetUserObjectInformation(IntPtr desktop, int index, StringBuilder name, int size, out int needed);
    [DllImport("wtsapi32.dll", CharSet=CharSet.Unicode)]
    static extern bool WTSQuerySessionInformation(IntPtr server, int session, int kind, out IntPtr data, out int bytes);
    [DllImport("wtsapi32.dll")] static extern void WTSFreeMemory(IntPtr data);

    public static bool InteractiveSession(int session) {
        IntPtr data; int bytes;
        if (session == 0 || !WTSQuerySessionInformation(IntPtr.Zero, session, 8, out data, out bytes)) return false;
        try { return bytes >= 4 && Marshal.ReadInt32(data) == 0; } // WTSActive
        finally { WTSFreeMemory(data); }
    }
    public static string InputDesktop() {
        IntPtr desktop = OpenInputDesktop(0, false, 1);
        if (desktop == IntPtr.Zero) return "unavailable";
        try {
            var name = new StringBuilder(128);
            int needed;
            return GetUserObjectInformation(desktop, 2, name, name.Capacity * 2, out needed)
                ? name.ToString() : "unavailable";
        } finally { CloseDesktop(desktop); }
    }
    public static Point Cursor() {
        Point point;
        if (!GetPhysicalCursorPos(out point)) throw new Win32Exception();
        return point;
    }
    public static void RestoreCursor(Point point) {
        var current = Cursor();
        if ((current.X != point.X || current.Y != point.Y) &&
            !SetPhysicalCursorPos(point.X, point.Y)) throw new Win32Exception();
        current = Cursor();
        if (current.X != point.X || current.Y != point.Y)
            throw new InvalidOperationException("The restored physical cursor position could not be verified.");
    }
    public static string ACLine() {
        PowerStatus power;
        if (!GetSystemPowerStatus(out power)) throw new Win32Exception();
        return power.ACLineStatus == 1 ? "Online" : power.ACLineStatus == 0 ? "Offline" : "Unknown";
    }
    public static void KeepAwake(bool enabled) {
        const uint Continuous = 0x80000000u;
        const uint SystemAndDisplay = 3u;
        if (SetThreadExecutionState(Continuous | (enabled ? SystemAndDisplay : 0u)) == 0)
            throw new InvalidOperationException("SetThreadExecutionState failed.");
    }
    public static void WakeDisplay() {
        SetThreadExecutionState(2); // ES_DISPLAY_REQUIRED, one reset
        PostMessage(new IntPtr(0xffff), 0x0112, new IntPtr(0xf170), new IntPtr(-1));
    }

    [DllImport("user32.dll")] static extern int GetDisplayConfigBufferSizes(uint flags, out uint paths, out uint modes);
    [DllImport("user32.dll")] static extern int QueryDisplayConfig(uint flags, ref uint paths, [Out] byte[] pathData,
        ref uint modes, [Out] byte[] modeData, IntPtr topology);
    [DllImport("user32.dll")] static extern int DisplayConfigGetDeviceInfo([In, Out] byte[] packet);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern bool EnumDisplaySettings(string device, int mode, [In, Out] byte[] settings);

    public sealed class Display {
        public string Device { get; set; }
        public int Width { get; set; }
        public int Height { get; set; }
        public int Hertz { get; set; }
        public string Hdr { get; set; }
        public int X { get; set; }
        public int Y { get; set; }
    }
    static byte[] Packet(int kind, int size, byte[] path, int offset) {
        var packet = new byte[size];
        BitConverter.GetBytes(kind).CopyTo(packet, 0);
        BitConverter.GetBytes(size).CopyTo(packet, 4);
        Array.Copy(path, offset, packet, 8, 12); // LUID and source or target ID
        return packet;
    }
    public static Display[] Displays() {
        const int OnlyActive = 2, PathSize = 72, ModeSize = 64;
        for (int attempt = 0; attempt < 3; attempt++) {
            uint paths, modes;
            int error = GetDisplayConfigBufferSizes(OnlyActive, out paths, out modes);
            if (error != 0) throw new Win32Exception(error);
            var path = new byte[paths * PathSize];
            var mode = new byte[modes * ModeSize];
            error = QueryDisplayConfig(OnlyActive, ref paths, path, ref modes, mode, IntPtr.Zero);
            if (error == 122) continue; // topology changed between the calls
            if (error != 0) throw new Win32Exception(error);
            var output = new Display[paths];
            for (int i = 0; i < paths; i++) {
                var source = Packet(1, 84, path, i * PathSize);
                error = DisplayConfigGetDeviceInfo(source);
                if (error != 0) throw new Win32Exception(error);
                string name = Encoding.Unicode.GetString(source, 20, 64).TrimEnd('\0');
                var advanced = Packet(15, 36, path, i * PathSize + 20);
                var color = Packet(9, 32, path, i * PathSize + 20);
                string hdr = "unknown";
                // GET_ADVANCED_COLOR_INFO_2 identifies actual HDR, separately from WCG.
                if (DisplayConfigGetDeviceInfo(advanced) == 0)
                    hdr = BitConverter.ToInt32(advanced, 32) == 2 ? "on" :
                        (BitConverter.ToUInt32(advanced, 20) & 16) != 0 ? "off (supported)" : "unsupported";
                else if (DisplayConfigGetDeviceInfo(color) == 0) {
                    uint flags = BitConverter.ToUInt32(color, 20);
                    hdr = (flags & 2) != 0 ? "advanced color on (HDR unconfirmed)" :
                        (flags & 1) != 0 ? "advanced color off" : "unsupported";
                }
                var settings = new byte[220]; // DEVMODEW
                BitConverter.GetBytes((short)settings.Length).CopyTo(settings, 68);
                if (!EnumDisplaySettings(name, -1, settings)) throw new Win32Exception();
                output[i] = new Display { Device = name, X = BitConverter.ToInt32(settings, 76),
                    Y = BitConverter.ToInt32(settings, 80), Width = BitConverter.ToInt32(settings, 172),
                    Height = BitConverter.ToInt32(settings, 176), Hertz = BitConverter.ToInt32(settings, 184), Hdr = hdr };
            }
            return output;
        }
        throw new InvalidOperationException("Display topology keeps changing");
    }
}

public static class LiveBatchDisk {
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool GetVolumeNameForVolumeMountPoint(string root, StringBuilder name, int size);

    public static string VolumeGuid(string root) {
        var name = new StringBuilder(64);
        if (!GetVolumeNameForVolumeMountPoint(root, name, name.Capacity)) throw new Win32Exception();
        return name.ToString();
    }

    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool GetVolumeInformation(string root, StringBuilder name, int size, IntPtr serial,
        IntPtr maxComponentLength, IntPtr filesystemFlags, IntPtr filesystemName, int filesystemSize);

    public static string VolumeLabel(string root) {
        var label = new StringBuilder(256);
        if (!GetVolumeInformation(root, label, label.Capacity, IntPtr.Zero, IntPtr.Zero,
            IntPtr.Zero, IntPtr.Zero, 0)) throw new Win32Exception();
        return label.ToString();
    }
}

public static class LiveBatchAudio {
    [ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface Enumerator {
        void EnumAudioEndpoints(int flow, int stateMask, out Collection devices);
        [PreserveSig] int GetDefaultAudioEndpoint(int flow, int role, out Device device);
    }
    [ComImport, Guid("0BD7A1BE-7A1A-44DB-8397-CC5392387B5E"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface Collection { void GetCount(out int count); void Item(int index, out Device device); }
    [ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface Device {
        void Activate();
        void OpenPropertyStore();
        void GetId([MarshalAs(UnmanagedType.LPWStr)] out string id);
    }
    [ComImport, Guid("F8679F50-850A-41CF-9C72-430F290290C8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface Policy {
        void Unused0(); void Unused1(); void Unused2(); void Unused3(); void Unused4();
        void Unused5(); void Unused6(); void Unused7(); void Unused8(); void Unused9();
        void SetDefaultEndpoint([MarshalAs(UnmanagedType.LPWStr)] string id, int role);
    }
    static Enumerator Open() {
        return (Enumerator)Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")));
    }
    static string Id(Device device) {
        try { string id; device.GetId(out id); return id; }
        finally { Marshal.ReleaseComObject(device); }
    }
    public static string[] Endpoints() {
        var enumerator = Open();
        try {
            Collection devices;
            enumerator.EnumAudioEndpoints(0, 1, out devices);
            try {
                int count;
                devices.GetCount(out count);
                var ids = new string[count];
                for (int i = 0; i < count; i++) {
                    Device device;
                    devices.Item(i, out device);
                    ids[i] = Id(device);
                }
                return ids;
            } finally { Marshal.ReleaseComObject(devices); }
        } finally { Marshal.ReleaseComObject(enumerator); }
    }
    public static string[] Defaults() {
        var enumerator = Open();
        try {
            var defaults = new string[3];
            for (int role = 0; role < defaults.Length; role++) {
                Device device;
                int result = enumerator.GetDefaultAudioEndpoint(0, role, out device);
                if (result == unchecked((int)0x80070490)) continue; // no endpoint
                Marshal.ThrowExceptionForHR(result);
                defaults[role] = Id(device);
            }
            return defaults;
        } finally { Marshal.ReleaseComObject(enumerator); }
    }
    public static void Restore(string[] original) {
        string[] current = Defaults();
        Policy policy = null;
        var errors = new System.Collections.Generic.List<Exception>();
        try {
            for (int role = 0; role < original.Length; role++) {
                if (original[role] == current[role]) continue;
                try {
                    if (original[role] == null) throw new InvalidOperationException("Audio role originally had no endpoint: " + role);
                    if (policy == null)
                        policy = (Policy)Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("870AF99C-171D-4F9E-AF0D-E63DF40C2BC9")));
                    policy.SetDefaultEndpoint(original[role], role);
                } catch (Exception error) { errors.Add(error); }
            }
        } finally { if (policy != null) Marshal.ReleaseComObject(policy); }
        current = Defaults();
        for (int role = 0; role < original.Length; role++)
            if (current[role] != original[role])
                errors.Add(new InvalidOperationException("Default endpoint read-back differs for audio role " + role));
        if (errors.Count != 0) throw new AggregateException(errors);
    }
}

// Synthetic input and window inspection for the unattended product-record stage. Every call
// does one bounded thing; sequences, waits and decisions live in the PowerShell that calls them.
public static class LiveBatchInput {
    [StructLayout(LayoutKind.Sequential)]
    public struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)]
    struct MouseInput { public int X, Y; public uint Data, Flags, Time; public IntPtr Extra; }
    [StructLayout(LayoutKind.Sequential)]
    struct KeyInput { public ushort Vk, Scan; public uint Flags, Time; public IntPtr Extra; }
    [StructLayout(LayoutKind.Explicit)]
    struct InputUnion {
        [FieldOffset(0)] public MouseInput Mouse;
        [FieldOffset(0)] public KeyInput Key;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct Input { public uint Kind; public InputUnion Data; }

    [DllImport("user32.dll", SetLastError=true)] static extern uint SendInput(uint count, Input[] inputs, int size);
    [DllImport("user32.dll")] static extern int GetSystemMetrics(int index);
    [DllImport("user32.dll")] static extern uint MapVirtualKey(uint code, uint kind);
    delegate bool EnumProc(IntPtr hwnd, IntPtr data);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc callback, IntPtr data);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr hwnd, StringBuilder name, int size);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr hwnd, StringBuilder text, int size);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint processId);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool IsWindow(IntPtr hwnd);
    [DllImport("user32.dll", SetLastError=true)] static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
    [DllImport("user32.dll", SetLastError=true)] static extern bool ClientToScreen(IntPtr hwnd, ref LiveBatchDesktop.Point point);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr GetProp(IntPtr hwnd, string name);
    [DllImport("user32.dll")] static extern IntPtr GetDlgItem(IntPtr dialog, int id);
    [DllImport("user32.dll", SetLastError=true)]
    static extern IntPtr SendMessageTimeout(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam, uint flags, uint timeout, out IntPtr result);
    [DllImport("user32.dll")] static extern int GetMenuItemCount(IntPtr menu);
    [DllImport("user32.dll")] static extern uint GetMenuItemID(IntPtr menu, int index);
    [DllImport("user32.dll")] static extern uint GetMenuState(IntPtr menu, uint item, uint flags);
    [DllImport("user32.dll")] static extern IntPtr GetSubMenu(IntPtr menu, int index);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern int GetMenuString(IntPtr menu, uint item, StringBuilder text, int size, uint flags);
    [DllImport("user32.dll", SetLastError=true)] static extern bool GetMenuItemRect(IntPtr hwnd, IntPtr menu, uint item, out Rect rect);
    [StructLayout(LayoutKind.Sequential)]
    struct IconId { public uint Size; public IntPtr Window; public uint Id; public Guid Guid; }
    [DllImport("shell32.dll")] static extern int Shell_NotifyIconGetRect(ref IconId id, out Rect rect);
    [DllImport("kernel32.dll", SetLastError=true)] static extern IntPtr OpenProcess(uint access, bool inherit, uint processId);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool GetProcessTimes(IntPtr process, out long created, out long exited, out long kernel, out long user);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool TerminateProcess(IntPtr process, uint code);
    [DllImport("ntdll.dll")] static extern int NtSuspendProcess(IntPtr process);
    [DllImport("ntdll.dll")] static extern int NtResumeProcess(IntPtr process);
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(LiveBatchDesktop.Point point);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr hwnd, uint flags);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll", SetLastError=true)] static extern bool RegisterHotKey(IntPtr hwnd, int id, uint modifiers, uint vk);
    [DllImport("user32.dll")] static extern bool UnregisterHotKey(IntPtr hwnd, int id);
    [DllImport("user32.dll")] static extern short GetAsyncKeyState(int vk);
    [DllImport("user32.dll", SetLastError=true)] static extern bool PostMessage(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);

    // ------------------------------------------------------------------------------------
    // Guards. No button goes down and no plain key is pressed unless what is on screen at
    // that moment is the window the step is meant for. The decision (Refusal) is pure; the
    // senders observe, decide and send in one call, with nothing in between.
    // ------------------------------------------------------------------------------------

    /// What was found at a point, or in the foreground, or holding a key.
    public sealed class Seen {
        public IntPtr Window, Root;
        public uint ProcessId;
        public string ClassName = "", RootClass = "";
        /// For a key that the target takes as a registered hotkey: whether the key is taken.
        public bool HotkeyTaken;
    }
    /// What a step expects to find before it sends.
    public sealed class Expect {
        /// The target in words, for the error.
        public string What = "";
        /// The process that must own the window. Always required.
        public uint ProcessId;
        /// The top-level window it must be, when the step knows the handle.
        public IntPtr Root;
        /// The top-level window's class, when known. A trailing * makes it a prefix.
        public string RootClass;
        /// For keys: the target never takes the foreground and receives this key as a
        /// registered hotkey (the picker). Then the key must be taken as a hotkey and a
        /// visible window of RootClass owned by ProcessId must exist; the foreground window
        /// is not asked, because by design it belongs to someone else.
        public bool Hotkey;
    }

    static bool ClassMatches(string expected, string actual) {
        if (expected == null) return true;
        if (expected.EndsWith("*")) return actual.StartsWith(expected.Substring(0, expected.Length - 1), StringComparison.Ordinal);
        return actual == expected;
    }
    public static string Describe(Seen seen) {
        if (seen == null || seen.Window == IntPtr.Zero) return "no window";
        return "process " + seen.ProcessId + ", window class '" + seen.ClassName + "', top-level class '" + seen.RootClass + "'";
    }
    /// Why a pointer press at a point must not be sent; null when it may.
    public static string ClickRefusal(Seen seen, Expect expect) {
        if (expect == null || expect.ProcessId == 0) return "the step names no process to click in";
        if (seen == null || seen.Window == IntPtr.Zero) return "there is no window at the point";
        if (seen.ProcessId != expect.ProcessId)
            return "the window at the point belongs to another process (expected process " + expect.ProcessId + ", found " + Describe(seen) + ")";
        if (expect.Root != IntPtr.Zero && seen.Root != expect.Root)
            return "the window at the point is not the expected window (found " + Describe(seen) + ")";
        if (!ClassMatches(expect.RootClass, seen.RootClass))
            return "the window at the point is not of class '" + expect.RootClass + "' (found " + Describe(seen) + ")";
        return null;
    }
    /// Why a plain key must not be sent; null when it may.
    public static string KeyRefusal(Seen seen, Expect expect) {
        if (expect == null || expect.ProcessId == 0) return "the step names no process to type to";
        if (expect.Hotkey) {
            if (seen == null || seen.Window == IntPtr.Zero || seen.ProcessId != expect.ProcessId)
                return "process " + expect.ProcessId + " shows no '" + expect.RootClass + "' window to take the key";
            if (!seen.HotkeyTaken)
                return "nobody holds the key as a hotkey, so it would go to the foreground window";
            return null;
        }
        if (seen == null || seen.Window == IntPtr.Zero) return "there is no foreground window";
        if (seen.ProcessId != expect.ProcessId)
            return "the foreground window belongs to another process (expected process " + expect.ProcessId + ", found " + Describe(seen) + ")";
        if (expect.Root != IntPtr.Zero && seen.Root != expect.Root)
            return "the foreground window is not the expected window (found " + Describe(seen) + ")";
        return null;
    }

    static string ClassOf(IntPtr hwnd) {
        var name = new StringBuilder(256);
        GetClassName(hwnd, name, name.Capacity);
        return name.ToString();
    }
    static Seen SeenWindow(IntPtr hwnd) {
        var seen = new Seen();
        if (hwnd == IntPtr.Zero) return seen;
        seen.Window = hwnd;
        seen.Root = GetAncestor(hwnd, 2);
        if (seen.Root == IntPtr.Zero) seen.Root = hwnd;
        GetWindowThreadProcessId(hwnd, out seen.ProcessId);
        seen.ClassName = ClassOf(hwnd);
        seen.RootClass = ClassOf(seen.Root);
        return seen;
    }
    /// The window at a screen point.
    public static Seen SeenAt(int x, int y) {
        return SeenWindow(WindowFromPoint(new LiveBatchDesktop.Point { X = x, Y = y }));
    }
    public static Seen SeenForeground() { return SeenWindow(GetForegroundWindow()); }
    /// Whether some thread holds this unmodified key as a registered hotkey.
    public static bool HotkeyTaken(int vk) {
        const int Probe = 0x7B17;
        if (RegisterHotKey(IntPtr.Zero, Probe, 0x4000, (uint)vk)) {
            UnregisterHotKey(IntPtr.Zero, Probe);
            return false;
        }
        return Marshal.GetLastWin32Error() == 1409; // ERROR_HOTKEY_ALREADY_REGISTERED
    }
    static Seen SeenForKey(int vk, Expect expect) {
        if (expect == null || !expect.Hotkey) return SeenForeground();
        var windows = Windows(expect.RootClass, expect.ProcessId);
        var seen = SeenWindow(windows.Length == 0 ? IntPtr.Zero : windows[0]);
        seen.HotkeyTaken = HotkeyTaken(vk);
        return seen;
    }

    /// Fail unless a press at this point would land in the expected window. Sends nothing.
    public static void Check(int x, int y, Expect expect) {
        string refusal = ClickRefusal(SeenAt(x, y), expect);
        if (refusal != null) throw new InvalidOperationException("Nothing was sent to " + expect.What + ": " + refusal + ".");
    }
    /// Press a button at the pointer, only if the window at the point is the expected one.
    public static void Press(int button, int x, int y, Expect expect) {
        Check(x, y, expect);
        Button(button, false);
    }
    /// Press a plain key, only if the expected process would receive it.
    public static void KeyDown(int vk, Expect expect) {
        string refusal = KeyRefusal(SeenForKey(vk, expect), expect);
        if (refusal != null)
            throw new InvalidOperationException("Nothing was sent to " + (expect == null ? "the target" : expect.What) + ": " + refusal + ".");
        Key(vk, false);
    }

    /// The modifier keys that are down right now (left and right Win, Ctrl, Alt, Shift).
    public static int[] HeldModifiers() {
        var held = new System.Collections.Generic.List<int>();
        foreach (int vk in new[] { 0x5B, 0x5C, 0xA2, 0xA3, 0xA4, 0xA5, 0xA0, 0xA1 })
            if ((GetAsyncKeyState(vk) & 0x8000) != 0) held.Add(vk);
        return held.ToArray();
    }

    /// Ask a window to close (WM_CLOSE) or to leave a menu loop (WM_CANCELMODE). A message,
    /// not input: it goes to that window only.
    public static void Post(IntPtr hwnd, uint message) {
        if (!PostMessage(hwnd, message, IntPtr.Zero, IntPtr.Zero)) throw new Win32Exception();
    }
    /// The visible top-level windows of a process, whatever their class.
    public static IntPtr[] ProcessWindows(uint processId) {
        var found = new System.Collections.Generic.List<IntPtr>();
        EnumWindows(delegate(IntPtr hwnd, IntPtr data) {
            uint owner;
            GetWindowThreadProcessId(hwnd, out owner);
            if (owner == processId && IsWindowVisible(hwnd)) found.Add(hwnd);
            return true;
        }, IntPtr.Zero);
        return found.ToArray();
    }
    public static string ClassName(IntPtr hwnd) { return ClassOf(hwnd); }
    /// Whether this id is still the process with this creation time.
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool GetExitCodeProcess(IntPtr process, out uint code);

    // Whether the process with this id and creation time is still running. A process that
    // has exited stays openable for as long as anyone holds a handle to it, with its
    // creation time intact; it is not running, and ending it again is refused by Windows
    // with "access denied". So an exited process counts as gone here.
    public static bool IsProcess(uint processId, long created) {
        IntPtr process = OpenProcess(0x1000, false, processId);
        if (process == IntPtr.Zero) return false;
        try {
            long actual, exited, kernel, user;
            if (!GetProcessTimes(process, out actual, out exited, out kernel, out user)) return false;
            return actual == created && !Exited(process);
        } finally { CloseHandle(process); }
    }
    static bool Exited(IntPtr process) {
        uint code;
        return GetExitCodeProcess(process, out code) && code != 259; // STILL_ACTIVE
    }

    static void Send(Input input, string what) {
        if (SendInput(1, new[] { input }, Marshal.SizeOf(typeof(Input))) != 1)
            throw new Win32Exception(Marshal.GetLastWin32Error(), "SendInput refused " + what);
    }

    /// One key transition by virtual key. Navigation keys and the Windows keys are extended.
    public static void Key(int vk, bool up) {
        bool extended = vk == 0x5B || vk == 0x5C || (vk >= 0x21 && vk <= 0x2E) || vk == 0x2C;
        var input = new Input { Kind = 1 };
        input.Data.Key.Vk = (ushort)vk;
        input.Data.Key.Scan = (ushort)MapVirtualKey((uint)vk, 0);
        input.Data.Key.Flags = (up ? 2u : 0u) | (extended ? 1u : 0u);
        Send(input, "key " + vk);
    }

    /// The virtual desktop: left, top, width, height in physical pixels.
    public static int[] VirtualScreen() {
        return new[] { GetSystemMetrics(76), GetSystemMetrics(77), GetSystemMetrics(78), GetSystemMetrics(79) };
    }
    /// The primary display's width and height.
    public static int[] PrimaryScreen() { return new[] { GetSystemMetrics(0), GetSystemMetrics(1) }; }

    /// Move the pointer to normalised virtual-desktop coordinates (0..65535).
    public static void Move(int normalX, int normalY) {
        var input = new Input { Kind = 0 };
        input.Data.Mouse.X = normalX;
        input.Data.Mouse.Y = normalY;
        input.Data.Mouse.Flags = 0x0001 | 0x8000 | 0x4000; // move, absolute, virtual desktop
        Send(input, "pointer move");
    }
    /// One button transition at the pointer: button 0 is left, 1 is right.
    public static void Button(int button, bool up) {
        var input = new Input { Kind = 0 };
        input.Data.Mouse.Flags = button == 0 ? (up ? 0x0004u : 0x0002u) : (up ? 0x0010u : 0x0008u);
        Send(input, "pointer button " + button);
    }

    /// Visible top-level windows of this class owned by this process (0 for any process).
    public static IntPtr[] Windows(string className, uint processId) {
        var found = new System.Collections.Generic.List<IntPtr>();
        var name = new StringBuilder(256);
        EnumWindows(delegate(IntPtr hwnd, IntPtr data) {
            uint owner;
            GetWindowThreadProcessId(hwnd, out owner);
            if ((processId == 0 || owner == processId) && IsWindowVisible(hwnd)) {
                name.Length = 0;
                GetClassName(hwnd, name, name.Capacity);
                if (name.ToString() == className) found.Add(hwnd);
            }
            return true;
        }, IntPtr.Zero);
        return found.ToArray();
    }
    /// Top-level windows of this class and exact title, visible or not.
    public static IntPtr[] WindowsTitled(string className, string title) {
        var found = new System.Collections.Generic.List<IntPtr>();
        var text = new StringBuilder(512);
        EnumWindows(delegate(IntPtr hwnd, IntPtr data) {
            text.Length = 0;
            GetClassName(hwnd, text, text.Capacity);
            if (text.ToString() == className) {
                text.Length = 0;
                GetWindowText(hwnd, text, text.Capacity);
                if (text.ToString() == title) found.Add(hwnd);
            }
            return true;
        }, IntPtr.Zero);
        return found.ToArray();
    }
    public static uint WindowProcess(IntPtr hwnd) { uint owner; GetWindowThreadProcessId(hwnd, out owner); return owner; }
    public static bool Exists(IntPtr hwnd) { return IsWindow(hwnd) && IsWindowVisible(hwnd); }
    public static string Title(IntPtr hwnd) {
        var text = new StringBuilder(512);
        GetWindowText(hwnd, text, text.Capacity);
        return text.ToString();
    }
    public static Rect WindowRect(IntPtr hwnd) {
        Rect rect;
        if (!GetWindowRect(hwnd, out rect)) throw new Win32Exception();
        return rect;
    }
    /// A client point of a window in screen coordinates.
    public static LiveBatchDesktop.Point ToScreen(IntPtr hwnd, int x, int y) {
        var point = new LiveBatchDesktop.Point { X = x, Y = y };
        if (!ClientToScreen(hwnd, ref point)) throw new Win32Exception();
        return point;
    }
    /// A window property's value, 0 when it is absent.
    public static long Property(IntPtr hwnd, string name) { return GetProp(hwnd, name).ToInt64(); }
    /// A dialog's control by its id (6 Yes, 7 No, 2 Cancel, 1 OK); zero when absent.
    public static IntPtr DialogControl(IntPtr dialog, int id) { return GetDlgItem(dialog, id); }

    public sealed class MenuItem {
        public uint Id; public string Text; public bool Enabled, Submenu, Separator;
        public int Left, Top, Right, Bottom;
    }
    /// The items of an open popup menu window (class #32768), with their screen rectangles.
    public static MenuItem[] MenuItems(IntPtr menuWindow) {
        IntPtr menu;
        if (SendMessageTimeout(menuWindow, 0x01E1, IntPtr.Zero, IntPtr.Zero, 2, 2000, out menu) == IntPtr.Zero ||
            menu == IntPtr.Zero)
            throw new InvalidOperationException("The popup window gave no menu handle.");
        int count = GetMenuItemCount(menu);
        if (count < 0) throw new InvalidOperationException("The popup menu could not be read.");
        var items = new MenuItem[count];
        var text = new StringBuilder(256);
        for (int i = 0; i < count; i++) {
            uint state = GetMenuState(menu, (uint)i, 0x400); // by position
            var item = new MenuItem();
            item.Submenu = GetSubMenu(menu, i) != IntPtr.Zero;
            item.Separator = (state & 0x800) != 0 && !item.Submenu;
            item.Enabled = (state & 0x3) == 0; // neither grayed nor disabled
            item.Id = item.Submenu ? 0 : GetMenuItemID(menu, i);
            text.Length = 0;
            GetMenuString(menu, (uint)i, text, text.Capacity, 0x400);
            item.Text = text.ToString();
            Rect rect;
            if (GetMenuItemRect(IntPtr.Zero, menu, (uint)i, out rect)) {
                item.Left = rect.Left; item.Top = rect.Top; item.Right = rect.Right; item.Bottom = rect.Bottom;
            }
            items[i] = item;
        }
        return items;
    }

    /// The screen rectangle of a notification icon, or null when the shell does not show it
    /// (the icon is in the overflow flyout, or the taskbar is hidden).
    public static int[] TrayIcon(IntPtr window, uint id) {
        var icon = new IconId { Window = window, Id = id };
        icon.Size = (uint)Marshal.SizeOf(typeof(IconId));
        Rect rect;
        if (Shell_NotifyIconGetRect(ref icon, out rect) != 0 || rect.Right <= rect.Left || rect.Bottom <= rect.Top)
            return null;
        return new[] { rect.Left, rect.Top, rect.Right, rect.Bottom };
    }

    /// A process's creation time (FILETIME ticks), which with its id identifies it.
    public static long Created(uint processId) {
        IntPtr process = OpenProcess(0x1000, false, processId);
        if (process == IntPtr.Zero) throw new Win32Exception();
        try {
            long created, exited, kernel, user;
            if (!GetProcessTimes(process, out created, out exited, out kernel, out user)) throw new Win32Exception();
            return created;
        } finally { CloseHandle(process); }
    }
    // Opens the process once and acts only when that handle's creation time is the expected one.
    static void Identified(uint processId, long created, uint access, string what, Func<IntPtr, int> action) {
        IntPtr process = OpenProcess(0x1000 | access, false, processId);
        if (process == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot open process " + processId + " to " + what);
        try {
            long actual, exited, kernel, user;
            if (!GetProcessTimes(process, out actual, out exited, out kernel, out user)) throw new Win32Exception();
            if (actual != created)
                throw new InvalidOperationException("Process " + processId + " is not the process that was identified; refusing to " + what + " it.");
            int status = action(process);
            if (status != 0) throw new InvalidOperationException("Could not " + what + " process " + processId + " (" + status + ").");
        } finally { CloseHandle(process); }
    }
    public static void Suspend(uint processId, long created) {
        Identified(processId, created, 0x0800, "suspend", NtSuspendProcess);
    }
    public static void Resume(uint processId, long created) {
        Identified(processId, created, 0x0800, "resume", NtResumeProcess);
    }
    // End the identified process. One that has already exited, or exits while this runs, is
    // success: TerminateProcess answers "access denied" for it, which is not a failure to end.
    public static void Terminate(uint processId, long created) {
        if (!IsProcess(processId, created)) return;
        Identified(processId, created, 0x0001, "end", delegate(IntPtr process) {
            if (Exited(process) || TerminateProcess(process, 1)) return 0;
            int error = Marshal.GetLastWin32Error();
            return Exited(process) ? 0 : error;
        });
    }
}

public static class LiveBatchRegistry {
    static readonly IntPtr User = new IntPtr(unchecked((int)0x80000001));
    static readonly string[] Keys = {
        @"Software\Microsoft\Windows\CurrentVersion\Run",
        @"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced",
        @"Control Panel\Keyboard"
    };
    static readonly string[] Names = {"mdcap", "DisabledHotkeys", "PrintScreenKeyForSnippingEnabled"};

    public sealed class RawValue {
        public bool Present;
        public uint Kind;
        public string Bytes;
    }

    [DllImport("advapi32.dll", CharSet=CharSet.Unicode)]
    static extern int RegOpenKeyEx(IntPtr key, string subkey, int options, int access, out IntPtr result);
    [DllImport("advapi32.dll", CharSet=CharSet.Unicode)]
    static extern int RegQueryValueEx(IntPtr key, string value, IntPtr reserved, out uint type, byte[] data, ref int size);
    [DllImport("advapi32.dll", CharSet=CharSet.Unicode)]
    static extern int RegSetKeyValue(IntPtr key, string subkey, string value, uint type, byte[] data, int size);
    [DllImport("advapi32.dll", CharSet=CharSet.Unicode)]
    static extern int RegDeleteKeyValue(IntPtr key, string subkey, string value);
    [DllImport("advapi32.dll")]
    static extern int RegCloseKey(IntPtr key);

    static void Check(int result) { if (result != 0) throw new Win32Exception(result); }

    public static RawValue Read(int index) {
        IntPtr key;
        int result = RegOpenKeyEx(User, Keys[index], 0, 1, out key);
        if (result == 2) return new RawValue { Bytes = "" };
        Check(result);
        try {
            uint kind;
            int size = 0;
            result = RegQueryValueEx(key, Names[index], IntPtr.Zero, out kind, null, ref size);
            if (result == 2) return new RawValue { Bytes = "" };
            Check(result);
            if (size < 0 || size > 65536) throw new InvalidDataException("Unexpected registry value size");
            var bytes = new byte[size];
            result = RegQueryValueEx(key, Names[index], IntPtr.Zero, out kind, bytes, ref size);
            if (result == 2) return new RawValue { Bytes = "" };
            Check(result);
            return new RawValue { Present = true, Kind = kind, Bytes = Convert.ToBase64String(bytes, 0, size) };
        } finally { RegCloseKey(key); }
    }

    public static void Write(int index, bool present, uint kind, string text) {
        if (!present) {
            int result = RegDeleteKeyValue(User, Keys[index], Names[index]);
            if (result != 2) Check(result);
        } else {
            byte[] bytes = Convert.FromBase64String(text);
            if (bytes.Length > 65536) throw new InvalidDataException("Unexpected registry value size");
            Check(RegSetKeyValue(User, Keys[index], Names[index], kind, bytes, bytes.Length));
        }
    }
}
