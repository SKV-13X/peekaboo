# Peekaboo's windows: are they visible, and where
Add-Type @"
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public class Win {
  public struct R { public int l, t, r, b; } delegate bool P(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool SetProcessDPIAware(); [DllImport("user32.dll")] static extern bool EnumWindows(P p, IntPtr l);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h); [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
  public static List<string> All() { SetProcessDPIAware(); var o = new List<string>();
    EnumWindows((h, l) => { var c = new StringBuilder(99); GetClassName(h, c, 99); if (c.ToString().StartsWith("Peekaboo")) { var t = new StringBuilder(99); GetWindowText(h, t, 99); R r; GetWindowRect(h, out r); uint p; GetWindowThreadProcessId(h, out p);
      o.Add(string.Format("{0} \"{1}\" pid {2} visible {3} at {4},{5} to {6},{7}", c, t, p, IsWindowVisible(h), r.l, r.t, r.r, r.b)); } return true; }, IntPtr.Zero); return o; } }
"@
[Win]::All()
