# DaysVita

DaysVita 是 DaysEngine 的 PS Vita 原生移植，基于 [superboo07/DaysEngine](https://github.com/superboo07/DaysEngine)。
保留上游署名和 MIT 许可证。原项目介绍见 [README.upstream.md](README.upstream.md)。

支持从自己的游戏安装文件运行 School Days（SD）、School Days HQ、Shiny Days 和 Cross Days，包含中文脚本兼容、中文字体、手柄操作、菜单与存档适配。

## 发布
完整构建仅发布在 https://space.bilibili.com/247857391 下的相关视频评论区，暂时不会发布在release页。

## 当前状态

VitaSDK 原生 ARMv7 构建可生成 VPK。School Days HQ、Shiny Days 和 Cross Days 均已进行超过 20 小时的测试。SD 仍待完整测试。

## 游戏数据

```text
ux0:data/DaysVita/
  school days HQ/       # EXE、DLL、Packs 和自有存档
  shiny days/
  cross days/
  school days 2005/    # SD.exe、PACKS/ 和可选的 SAVE/
```

游戏只从 `ux0:data/DaysVita/` 读取。首次启动会在新设置文件尚不存在时导入旧的引擎和启动器设置；游戏和存档不会自动迁移。

请自行提供合法取得的完整游戏。仓库不包含商业游戏资源、游戏 EXE/DLL、GPK、存档、保护层密钥或模块转储。`back`、`bak` 备份目录不参与资源加载。

Cross Days 部分版本需要从自己的运行环境导出 `CrossDays.key` / `CrossDays.packkey`，工具见 `tools/extract-crossdays-*.py`。这些文件只放在本地游戏目录，不能提交。

## 构建

本分支仅维护 Vita 构建，已移除上游 Android 工程、桌面分发脚本、容器及 IDE 配置。通用引擎、格式工具与测试继续保留。

见 [Vita 构建指南](docs/VITA.md)。Vita C 入口和 CMake 配置位于 `vita/`；SDL 本地修改以 `patches/sdl3-vita.patch` 保存。默认生成无商业图片的文字菜单资源，现有菜单素材不随源码发布。

其他说明见[文档索引](docs/README.md)，维护脚本和测试入口见[工具索引](tools/README.md)。

源码分为[引擎与启动器](src/README.md)、[共享 Rust 库](crates/README.md)和 [Vita 平台工程](vita/README.md)。[项目素材](assets/README.md)、[上游依赖](third_party/README.md)和[依赖补丁](patches/README.md)各有目录说明。

## 操作说明

以下是 PS Vita 默认按键。剧情选项出现时，方向键用于选择，**×** 用于确认。

### 启动器

| 位置 | 按键 | 操作 |
| --- | --- | --- |
| 游戏选择页 | ←／→ | 切换选中的游戏 |
| 游戏选择页 | ×／○ | 确认／退出启动器 |
| 游戏选择页 | △ | 打开启动器设置 |
| School Days HQ 二级菜单 | △ | 在 HQ 与 SD 之间切换 |
| 游戏二级菜单 | ×／○ | 启动游戏／返回游戏选择页 |

启动器设置包含文件工具和背景音乐选项。Cross Days 安装所需的密钥和文件工具用法见[文件工具说明](docs/TOOLS.md)。

### 游戏内

| 按键 | 默认操作 |
| --- | --- |
| 方向键 | 在菜单和剧情选项中移动 |
| × | 确认菜单、剧情选项或工具栏项目。普通播放时暂停／继续 |
| ○ | 菜单中返回。剧情选项中的行为因游戏而异 |
| ↑／↓ | 普通播放时进入／离开顶部工具栏 |
| ←／→ | 工具栏内移动。普通播放时回退约 5 秒／跳到下一句 |
| △ | 切换 AUTO |
| □ | 跳到当前场景的剧情选项（如有） |
| L／R | 降低／提高播放速度 |
| SELECT | 打开游戏选项 |

**START** 用于退出。HQ、Shiny Days 和 Cross Days 在普通播放中响应退出，剧情选项或工具栏聚焦时会先处理取消操作。SD 中按 START 会退出程序。若要从 SD 返回启动器，可在游戏选项中先返回标题，再从标题菜单选择退出。

**SD** 支持前屏轻点，效果相当于鼠标左键。可以点击菜单、存档槽、剧情选项和播放工具栏。也可按下右摇杆聚焦工具栏。工具栏和好感度条一起显示，约 5 秒无操作后一起淡出。聚焦工具栏时按 **↓** 会立即开始淡出。存读档页可用 **L／R** 翻页。

在 Vita 上，HQ、Shiny Days 和 Cross Days 固定使用 16:9，SD 保留 4:3。

## 存档与调试

更换版本前备份存档。Cross Days 的 `.DAT` 仅写入原 EXE 接受的记录，DaysVita 的额外选择历史保存在相邻 `.daysengine` 文件中。应用设置位于 `ux0:data/DaysVita/DaysVita.ini` 和 `launcher-settings.ini`，日志位于同目录的 `DaysVita.log` 和 `native-errors.log`。

## 许可证与致谢

感谢 [OpenAI Codex](https://github.com/codex) 协助 DaysVita 的开发、调试和文档维护。

- 引擎：MIT，保留 superboo07 上游署名，见 [LICENSE](LICENSE)。
- SDL：zlib，源码由 Git 子模块提供。
- FFmpeg：依所使用的实际配置遵守 LGPL/GPL；静态链接版本的分发需提供对应源码和重新链接所需材料。
- Noto Sans：SIL Open Font License，见 `assets/OFL-NotoSansTC.txt`；本分支使用 Noto Sans SC 字形。
- 启动器按键图标来自 [JK2VITA](https://github.com/NDRWhun/JK2VITA)，感谢 NDRWhun 和上游贡献者。原始 SVG 与派生图集按 [GPLv2](assets/button-icons/LICENSE-GPL-2.0.txt) 分发。上游提交、修改记录和源文件随附方式见[图标来源说明](assets/button-icons/NOTICE.md)。

School Days、Shiny Days、Cross Days 及其图像、音乐和商标属于各自权利人。本项目与原作发行商无关联。
