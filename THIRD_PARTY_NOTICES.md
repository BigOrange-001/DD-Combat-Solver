# 源码来源与第三方依赖

`dd-data` 包含项目所有者授权复用的 dd-sim 战斗数据解析代码，来源固定提交 `3fbb993dd96c5d6151aa65504d101c0bb586f528`。该来源提交没有开源许可证。

Rust 搜索线程池和 Windows 求解器的分配器依赖使用 Cargo 获取。相关 MIT 许可和版权声明见 [steam-search-MIT.txt](licenses/steam-search-MIT.txt)。

外置面板使用 Microsoft Edge WebView2 SDK `1.0.3595.46` 的 NuGet 包。预编译包随附的 WebView2 组件适用 [许可](licenses/WebView2-LICENSE.txt) 和 [声明](licenses/WebView2-NOTICE.txt)。游戏内面板使用 Microsoft Edge、Pillow 和 websocket-client。Python 依赖由用户按 `requirements.txt` 安装。

路线搜索设计参考了 [Torch 的 CombatSolver](https://github.com/Torch1230/CombatSolver/tree/5c773caaec742bc55588bc9ee21c361326a732f0)。本项目实现了自己的搜索、战斗模拟和界面，未复制该项目源码。

Windows 一键启动器使用 PyInstaller 打包。包内包含 Python 运行时、Pillow 和 websocket-client。随 Release 提供打包依赖的许可声明。
