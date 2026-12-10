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
