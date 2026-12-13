# DaysVita

DaysVita 是 DaysEngine 的 PS Vita 原生移植，基于 [superboo07/DaysEngine](https://github.com/superboo07/DaysEngine)。
保留上游 Git 历史及 MIT 许可证。原上游介绍见 [README.upstream.md](README.upstream.md)。

支持从用户自己的安装文件读取 School Days HQ、Shiny Days 和 Cross Days，包含中文脚本兼容、中文字体、手柄操作、菜单与存档适配。

## 当前状态

VitaSDK 原生 ARMv7 构建能够生成 VPK，Vita3K 和实机已有运行反馈。项目仍在修复阶段；最新 School Days 存档倒计时及好感度结算修改已编译，但尚未完成运行回归。不要把构建成功理解为三款游戏全部流程通过。

## 游戏数据

```text
ux0:data/DaysVita/
  school days HQ/       # EXE、DLL、Packs 和自有存档
  shiny days/
  cross days/
```

游戏只从 `ux0:data/DaysVita/` 读取。如果游戏仍在旧的 `ux0:data/days engine/`，请关闭应用后将对应游戏的整份子目录移到 `ux0:data/DaysVita/`。首次启动会在新设置文件尚不存在时导入旧的引擎和启动器设置；游戏和存档不会自动迁移。

请自行提供合法取得的完整游戏。仓库不包含商业游戏资源、游戏 EXE/DLL、GPK、存档、保护层密钥或模块转储。`back`、`bak` 备份目录不参与资源加载。

Cross Days 部分版本需要从自己的运行环境导出 `CrossDays.key` / `CrossDays.packkey`，工具见 `tools/extract-crossdays-*.py`。这些文件只放在本地游戏目录，不能提交。

## 构建

本分支仅维护 Vita 构建，已移除上游 Android 工程、桌面分发脚本、容器及 IDE 配置。通用引擎、格式工具与测试继续保留。

见 [Vita 构建指南](docs/VITA.md)。Vita C 入口和 CMake 配置位于 `vita/`；SDL 本地修改以 `patches/sdl3-vita.patch` 保存。默认生成无商业图片的文字菜单资源，现有个人菜单图片不随源码发布。

其他说明见[文档索引](docs/README.md)，维护脚本和测试入口见[工具索引](tools/README.md)。

源码分为[引擎与启动器](src/README.md)、[共享 Rust 库](crates/README.md)和 [Vita 平台工程](vita/README.md)。[项目素材](assets/README.md)、[上游依赖](third_party/README.md)和[依赖补丁](patches/README.md)各有目录说明。

## 启动器工具

主页按 **△** 打开设置，提供 Cross Days 密钥生成和背景音乐选项。操作和密钥要求见 [docs/TOOLS.md](docs/TOOLS.md)。

## 存档与调试

更换版本前备份存档。Cross Days 的 `.DAT` 仅写入原 EXE 接受的记录，DaysVita 的额外选择历史保存在相邻 `.daysengine` 文件中。应用设置位于 `ux0:data/DaysVita/DaysVita.ini` 和 `launcher-settings.ini`，日志位于同目录的 `DaysVita.log` 和 `native-errors.log`。

## 许可证与致谢

- 引擎：MIT，保留 superboo07 上游署名，见 [LICENSE](LICENSE)。
- SDL：zlib，源码由 Git 子模块提供。
- FFmpeg：依所使用的实际配置遵守 LGPL/GPL；静态链接版本的分发需提供对应源码和重新链接所需材料。
- Noto Sans：SIL Open Font License，见 `assets/OFL-NotoSansTC.txt`；本分支使用 Noto Sans SC 字形。
- 启动器按键图标来自 [JK2VITA](https://github.com/NDRWhun/JK2VITA)，感谢 NDRWhun 和上游贡献者。原始 SVG 与派生图集按 [GPLv2](assets/button-icons/LICENSE-GPL-2.0.txt) 分发。上游提交、修改记录和源文件随附方式见[图标来源说明](assets/button-icons/NOTICE.md)。

School Days、Shiny Days、Cross Days 及其图像、音乐和商标属于各自权利人。本项目与原作发行商无关联。
