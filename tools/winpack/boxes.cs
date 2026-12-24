// Finds and closes the message boxes of a test program. Compiled by run.ps1 with the C# 5 compiler of Windows.
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace RusterTests {
    public static class Boxes {
        delegate bool EnumProc(IntPtr h, IntPtr arg);
        [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr arg);
        [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr parent, EnumProc f, IntPtr arg);
        [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
        [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder s, int max);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessageTimeoutW(IntPtr h, uint msg, IntPtr max, StringBuilder s, uint flags, uint ms, out IntPtr result);
        [DllImport("user32.dll")] static extern bool PostMessageW(IntPtr h, uint msg, IntPtr w, IntPtr l);
        [DllImport("kernel32.dll")] public static extern uint SetErrorMode(uint mode);

        static readonly List<IntPtr> seen = new List<IntPtr>();
        static int seenPid; // window handles are reused, so what was seen counts for one process only

        static string ClassOf(IntPtr h) {
            StringBuilder s = new StringBuilder(64);
            GetClassNameW(h, s, s.Capacity);
            return s.ToString();
        }

        // WM_GETTEXT: GetWindowText cannot read the controls of another process.
        static string TextOf(IntPtr h) {
            StringBuilder s = new StringBuilder(2048);
            IntPtr n;
            SendMessageTimeoutW(h, 0x000D, (IntPtr)s.Capacity, s, 2, 1000, out n); // SMTO_ABORTIFHUNG
            return s.ToString();
        }

        /// The title and text of a message box of process `pid` that was not seen before, and closes it; null if there is none.
        public static string CloseOne(int pid) {
            if (pid != seenPid) { seen.Clear(); seenPid = pid; }
            IntPtr box = IntPtr.Zero;
            EnumWindows(delegate(IntPtr h, IntPtr arg) {
                uint owner;
                GetWindowThreadProcessId(h, out owner);
                if (owner != (uint)pid || !IsWindowVisible(h) || ClassOf(h) != "#32770") return true;
                box = h;
                return false;
            }, IntPtr.Zero);
            if (box == IntPtr.Zero) return null;
            string found = null;
            if (!seen.Contains(box)) {
                seen.Add(box);
                System.Threading.Thread.Sleep(100); // let it finish opening
                string text = "";
                EnumChildWindows(box, delegate(IntPtr h, IntPtr arg) {
                    if (ClassOf(h) == "Static") {
                        string t = TextOf(h);
                        if (t.Length > text.Length) text = t; // the icon is a Static too
                    }
                    return true;
                }, IntPtr.Zero);
                found = TextOf(box) + ": " + text;
            }
            PostMessageW(box, 0x0010, IntPtr.Zero, IntPtr.Zero); // WM_CLOSE is OK for a box with only an OK button
            return found;
        }
    }
}
