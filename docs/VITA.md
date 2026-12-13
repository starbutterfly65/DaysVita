# Vita 构建与验证

## 前提

- VitaSDK（本地已验证版本为 2026.08.1-1 / GCC 15.2.0）。
- Rust nightly 与 `rust-src`，支持 `armv7-sony-vita-newlibeabihf` 的 build-std。
- CMake、Ninja、Python 3 + Pillow。
- 可用于 bindgen 的 libclang。
- ARM Vita FFmpeg 静态库及匹配头文件：必须启用 WMV3 NEON；脚本会校验符号并检查 Rust/C ABI。

```powershell
git submodule update --init --recursive
git -C third_party/sdl apply ../../patches/sdl3-vita.patch
rustup component add rust-src --toolchain nightly
python -m pip install Pillow
```

然后按 SDL 上游的 Vita 构建方式，在 `third_party/sdl/build-vita` 生成 `libSDL3.a`。
如补丁已应用，不要重复执行 `git apply`。SDL 的对应基线由仓库 gitlink 固定。

```powershell
$env:VITASDK = 'D:/tools/vitasdk'
$env:LIBCLANG_PATH = 'D:/tools/LLVM/bin'
python tools/assets/prepare-public-launcher.py
powershell -ExecutionPolicy Bypass -File tools/build-vita.ps1 -Sdk $env:VITASDK -FfmpegDir 'D:/deps/ffmpeg-vita'
```

若 SDL 库不在默认目录，设置 `DAYSENGINE_SDL3_LIB_DIR`。源码路径带空格时，Windows Vita 工具链可能需要将工作树放在无空格目录。也可用 `tools/build-vita.ps1 -SelfOnly` 生成 SELF，再用 VitaSDK 的 `vita-mksfoex` 和 `vita-pack-vpk` 打包。

产物：`vita/build-daysengine/daysengine_vita_probe.vpk`。本仓库未自动发布现有个人 VPK，其中的自有菜单素材未纳入公开构建输入。

## School Days 2005 运行适配

将自己的 `SD.exe` 和 `PACKS/` 放到 `ux0:data/DaysVita/school days 2005/`，保留同一安装下的编号增量包。在启动器按 △，从设置菜单进入 **School Days 2005**。游戏从原版 GPK 加载标题、剧情控制条、存读档、回放、OPTION、BACKLOG 和确认窗口素材。

- 标题和菜单用方向键导航、× 确认、○ 返回。游戏中也沿用另外三部作品的手柄习惯：× 确认或暂停，○ 取消，方向键操作剧情选项。
- 剧情中 △ 切换 AUTO，□ 跳到本段的剧情选项，SELECT 打开 OPTION，右摇杆按下切换顶部控制条焦点。焦点位于控制条时，左右方向键移动项目，× 执行。焦点离开控制条时，左方向键回退五秒，右方向键跳至下一句。L／R 调节速度，START 退出。
- 顶部控制条保留原版暂停、四档速度、AUTO、OPTION、BACKLOG 和 SAVE 项目。对应存读档页有 `001–010` 十个页签，每页十槽，L／R 翻页。
- 存读档界面有 `001–010` 十个页签，每页十槽。L／R 翻页，方向键也可选择页签和存档槽。写入后保留当前页与当前槽。
- 将 PC 的 `SDLOCAL*.DAT` 复制到游戏目录下的 `SAVE/` 即可读取。Vita 新建与覆盖的存档写入 `DaysVita-SD2005-*.save`。旧版自动进度 `DaysVita-SD2005.resume` 在第 10 页最后一个空槽可读。

构建适配版时，传给 `build-vita.ps1 -FfmpegDir` 的 FFmpeg 在现有 WMV3 NEON 和 Vorbis 配置上增加 `--enable-decoder=wmav1,wmav2,wmapro`。WMA 语音沿用 ASF 解复用。2005 版 JPEG 静态图由纯 Rust 解码器处理。

剧情画布按原版脚本的 `ChgBLay` 尺寸与中心位置显示。普通剧情使用 640×348，OP 等全画面段落使用 640×480；`SysOff`／`SysOn` 控制原版顶部系统栏的显隐。宽屏上的留边取决于当前段落画幅。脚本识别和资源覆盖已针对完整原版安装检查。CGS 角色层与嘴型动画、其他特殊系统画面、回放时序和菜单细节仍需对照 PC 版验证。

## 验证边界

移植过程中已多次构建 VPK、检查包结构与 FFmpeg ABI，并收到 Vita3K/实机反馈。这份可发布源码树使用通用菜单素材；在新路径完整重建仍需验证。主机完整运行测试需要另行配置 SDL3 / FFmpeg，纯格式库可独立测试：

```powershell
cargo test --locked -p days-ui -p days-font -p days-gpk -p days-script -p days-save -p days-route --lib
```

## 内存设置

`vita/vita/vita_runtime.c` 当前设置 newlib heap 240 MiB、Sony libc heap 4 MiB、主线程栈 8 MiB。`ATTRIBUTE2=12` 申请扩展主内存。实际可用空间仍取决于图形驱动及运行环境，不能把设置总额当作实机剩余内存。

## 已知问题

- School Days 章节存档倒计时/好感度条最新修复尚待运行验证。
- 先前实机启动失败日志有 184 MiB realloc 失败记录；目前还不能证明 PNG 尺寸保护解决了这个启动问题。
- 字体初始化与整库脚本扫描的内存、启动耗时仍需继续分析。

启动器主页的 △ 设置及文件处理规则见 [TOOLS.md](TOOLS.md)。
