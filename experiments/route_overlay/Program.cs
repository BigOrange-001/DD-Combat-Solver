using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

namespace DDRouteOverlay;

internal static class Program
{
    [STAThread]
    private static int Main(string[] args)
    {
        if (args.Length != 3 || !Uri.TryCreate(args[0], UriKind.Absolute, out var origin)
            || origin.Scheme != Uri.UriSchemeHttp || origin.Host != "127.0.0.1"
            || !int.TryParse(args[1], out int gamePid))
            return 2;
        ApplicationConfiguration.Initialize();
        using var overlay = new Overlay(origin, gamePid, args[2]);
        Application.Run(overlay);
        return overlay.Failed ? 1 : 0;
    }
}

internal sealed class Overlay : Form
{
    private readonly Process game;
    private readonly System.Windows.Forms.Timer visibility = new() { Interval = 160 };
    private readonly WebView2 view = new() { Dock = DockStyle.Fill };

    public bool Failed { get; private set; }

    public Overlay(Uri url, int gamePid, string userDataDirectory)
    {
        Text = "DD 战斗路线";
        MinimumSize = new Size(260, 110);
        StartPosition = FormStartPosition.Manual;
        var area = Screen.PrimaryScreen!.WorkingArea;
        Bounds = new Rectangle(area.Right - 590, area.Top + 45, 576, 300);
        game = Process.GetProcessById(gamePid);
        Controls.Add(view);
        var loading = new Label
        {
            Dock = DockStyle.Fill, Text = "正在连接游戏", TextAlign = ContentAlignment.MiddleCenter
        };
        Controls.Add(loading);
        loading.BringToFront();
        Shown += async (_, _) =>
        {
            try
            {
                var environment = await CoreWebView2Environment.CreateAsync(userDataFolder: userDataDirectory);
                await view.EnsureCoreWebView2Async(environment);
                view.CoreWebView2.Settings.AreDevToolsEnabled = false;
                view.CoreWebView2.Settings.AreDefaultContextMenusEnabled = false;
                view.CoreWebView2.WebMessageReceived += (_, eventArgs) =>
                {
                    if (eventArgs.Source != url.AbsoluteUri) return;
                    switch (eventArgs.TryGetWebMessageAsString())
                    {
                        case "expanded": ResizePanel(760, 570); break;
                        case "compact": ResizePanel(576, 300); break;
                        case "mini": ResizePanel(600, 120); break;
                        case "badge": ResizePanel(400, 120); break;
                    }
                };
                view.CoreWebView2.NavigationStarting += (_, eventArgs) => eventArgs.Cancel = eventArgs.Uri != url.AbsoluteUri;
                view.CoreWebView2.NewWindowRequested += (_, eventArgs) => eventArgs.Handled = true;
                view.CoreWebView2.DownloadStarting += (_, eventArgs) => eventArgs.Cancel = true;
                view.Source = url;
                loading.Visible = false;
                visibility.Start();
            }
            catch (Exception error)
            {
                Failed = true;
                loading.Text = "悬浮窗无法启动\n" + error.Message;
            }
        };
        visibility.Tick += (_, _) =>
        {
            if (game.HasExited)
            {
                Close();
                return;
            }
            if (WindowState == FormWindowState.Minimized)
                return;
            GetWindowThreadProcessId(GetForegroundWindow(), out int foreground);
            game.Refresh();
            TopMost = foreground == game.Id || foreground == Environment.ProcessId;
        };
        FormClosed += (_, _) =>
        {
            visibility.Dispose();
            game.Dispose();
        };
    }

    private void ResizePanel(int width, int height)
    {
        if (WindowState != FormWindowState.Normal) return;
        Rectangle area = Screen.FromControl(this).WorkingArea;
        width = Math.Min(width, area.Width);
        height = Math.Min(height, area.Height);
        Bounds = new Rectangle(Math.Clamp(Left, area.Left, area.Right - width),
            Math.Clamp(Top, area.Top, area.Bottom - height), width, height);
    }

    protected override bool ShowWithoutActivation => true;

    [DllImport("user32.dll")]
    private static extern nint GetForegroundWindow();

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(nint window, out int process);
}
