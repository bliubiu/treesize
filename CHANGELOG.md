# 更新日志

本文件记录 treesize 项目的显著变更。

格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，
版本号遵循 [语义化版本](https://semver.org/lang/zh-CN/)。

## [未发布]

### 新增

- **Windows 快速目录枚举器** `infrastructure/win_enum.rs`
  - 基于 `GetFileInformationByHandleEx(FileIdExtdDirectoryInfo)`，64 KB 8 字节对齐缓冲，
    一次系统调用同时取回文件名、类型、逻辑长度、**分配大小**、修改时间、reparse tag
  - 字段偏移全部用 `std::mem::offset_of!` 从结构体定义推导，读取前逐字段做边界检查
  - 非配对 UTF-16 代理项容错解码，保留原始 `OsStr`，保证拼接路径始终可打开
  - 支持扩展路径（`\\?\`）与 UNC 路径
  - 打开后立即试填缓冲：FAT32 与部分网络重定向器允许打开目录却在列举时才报错，
    提前探明才能干净回落，而不是吐出半个目录后失败
- **跨平台目录读取门面** `infrastructure/dir_reader.rs`
  - `EntryKind` / `RawEntry` 统一 Windows 快速路径与 `std::fs::read_dir` 回落路径
  - `allocated_size_of()` 供单文件扫描使用，走 `FileStandardInfo.AllocationSize`
- `--apparent-size` 命令行参数：默认统计**占用空间**，显式指定时统计**逻辑长度**
- **GUI 磁盘内容变化自动感知（USN Journal 轮询）** `gui/app/watch_ctl.rs`
  - 扫描成功后记录当前根所在卷的 `(Journal ID, NextUsn)` 作为基线；后台线程每 3 秒
    查询一次 USN，`NextUsn` 增长或 Journal 重置即判定磁盘内容发生变化
  - 检测到变化时通过 `egui::Context::request_repaint` 唤醒空闲 UI，顶部显示
    「检测到磁盘内容变化，当前数据可能已过期」提示条，由用户点击「重新扫描」手动刷新
  - 读取卷设备需要权限：普通用户打开 `\\.\X:` 失败时不建立基线，自动感知自动关闭，
    不影响正常扫描
  - 选择 USN 而非 `ReadDirectoryChangesW` 递归监听：一次查询覆盖整卷、内核维护、
    不会耗尽句柄或丢事件；新增 4 个单元测试覆盖 USN 变化判定
- 扫描引擎对比分析文档 `docs/06-扫描引擎对比分析.md`
- **文件与目录对比（P1 只读）**
  - 领域模型 `domain/diff/{text,compare,ports}.rs`：行/行内片段、差异段与 unified 导出；
    目录条目六态、配对键、大小/时间/哈希三档比较阶梯、子树差异计数向祖先传播
  - 应用服务 `application/{content_diff_service,dir_diff_service}.rs`：
    内容对比负责二进制/超限降级，目录对比负责枚举→配对→并行比较→汇总
  - 基础设施 `infrastructure/{text_source,line_diff_engine,fs_entry_source,hashing}.rs`：
    BOM/UTF-16/编码猜测/mmap、`similar 2.7` 适配与字符级行内细化、复用 `dir_reader` 的枚举、
    BLAKE3 哈希（重复文件扫描改为共用同一实现）
  - CLI 新增 `treesize diff` / `treesize diff-dir`：支持 unified / side-by-side / JSON / CSV，
    `stdout` 只放差异本体，口径回显写 `stderr`；退出码 0 无差异 / 1 有差异 / 2 失败
  - GUI 新增「对比」Tab：文件并排虚拟滚动 + 行内高亮 + F8 差异导航；目录六态列表，
    点击差异文件打开独立并排窗口；比较在后台线程执行，不阻塞 UI
  - `hash` 口径不再沿用 mtime 的"时间接近即相同"捷径：大小、时间都相同但内容被替换的文件
    也能被哈希捕获（新增回归测试 `hash_mode_catches_same_size_same_time_change`）
  - 新增 34 项对比相关测试（领域 17、应用 11、CLI 集成 6），`tests/cli_compare.rs`
    覆盖退出码、JSON 结构、二进制降级、目录状态与过滤、hash 口径 CSV
- 文件与目录对比实现说明文档 `docs/09-文件与目录对比功能实现说明.md`
- **目录同步（P2：Update / Mirror）**
  - 领域 `domain/sync.rs`：`SyncMode` / `DeleteMode` / `ConflictPolicy` / `SafetyPolicy`、
    七种动作与 0–4 执行阶段、风险分级、纯函数 `build_plan` 生成可复核计划
  - 安全阀：源为空、路径嵌套、空间不足、删除超阈值（`max(20, 目标条目 5%)`）、类型冲突；
    分别由 `--allow-empty-source` / `--force` / `--allow-type-replace` 控制
  - 执行器 `infrastructure/sync_executor.rs`：同目录临时文件 + `sync_all` + 可选 BLAKE3 复核 + rename；
    覆盖前按策略删除（默认回收站，**回收站不可用即报错，不降级为永久删除**）；
    回设源 mtime；Windows 长路径统一 `\\?\` 前缀
  - 应用 `application/sync_service.rs`：目标不存在时按空目录生成计划（支持首次同步到新目录）、
    可用空间预检、逐条进度回调、`--on-error=continue|stop`、可取消
  - CLI `treesize sync SOURCE TARGET`：默认 update + dry-run，`--execute` 才写盘；
    支持 `--report` JSON 与 `--audit` JSONL（不含文件内容）；退出码 0/1/2
  - GUI 对比页新增「同步…」：生成计划 → 逐条勾选 → 二次确认 → 后台执行与实时进度，可取消
  - 新增 28 项同步测试（领域 11、执行器 4、应用 5、CLI 集成 6、GUI 无头渲染 2）
- 同步功能实现说明文档 `docs/10-同步功能实现说明.md`

### 变更

- **egui / eframe / egui_extras 0.27 → 0.30（F1 依赖升级）**
  - 选版依据：egui 0.31+ 的 MSRV 为 1.81+（0.32 起 1.85，0.34 起 1.92，0.36 起 1.95），本项目锁定 MSRV 1.80，0.30 为可达的最高版本；顺带完成 winit 0.29 → 0.30
  - API 适配：`FontData` 入表改 `Arc<FontData>`；`Label::wrap(false)` → `wrap_mode(TextWrapMode::Extend)`；`DragValue::clamp_range` → `range`；`Slider::clamp_to_range` → `clamping(SliderClamping::Always)`；`from_id_source`/`id_source` → `from_id_salt`/`id_salt`；eframe app creator 回调改为返回 `Result`
  - **主题系统适配（关键）**：egui 0.30 引入 Theme 系统，eframe 默认 `ThemePreference::System` 与手写 `set_visuals` 冲突导致明暗混渲染；`apply_theme` 改为先 `set_theme` 显式锁定主题、再把调色板写满 Dark/Light 两个主题
  - 残留说明：clippy 仍提示 glutin 0.32/winit 0.30 的 future-incompat，为上游 **build script 宏分号 lint**（rust issue #79813），winit 0.31（beta）修复；而支持 winit 0.31 的 egui 版本 MSRV ≥ 1.92，待 MSRV 策略调整后随 egui 升级消除
  - 验证：`cargo test` 225 全绿、clippy 自身零告警、GUI 冒烟（仪表盘/对比页并排高亮/设置面板）全部正常
- **`gui/app.rs` 拆分重构（F8）**：1446 → 499 行（回到 500 行警戒线内），纯搬移零逻辑改动：
  - `gui/app/tabs.rs`：Tab 枚举、分组标签、TopFilesSortBy（对外路径 `crate::gui::app` 保持不变）
  - `gui/app/repaint.rs`：帧调度纯函数 + 4 个测试
  - `gui/app/chrome.rs`：工具栏/设置窗口/删除确认/状态栏/Tab 栏 + `detect_system_dark_mode`/`delete_path`
  - `gui/app/collect_panel.rs`：收集面板渲染与收集操作 + `dir_size_recursive` 及其测试
  - `gui/app/views.rs`：各 Tab 渲染入口的分发层
- **GUI 审查整改（docs/11 报告 U1-U9/F2-F7/F9）**
  - Tab 栏重排为「核心视图 | 数据分析 | 维护管理」连续分组，「数据分析」「维护管理」标签不再重复出现
  - Tab 徽标为 0 时不再显示（收集/分类/重复/浪费四处）
  - 仪表盘四张统计卡片均分铺满整行宽度；「空间分布 Top 8」条形图取消 800px 限宽，占满可用宽度
  - 快速洞察「重复文件：未分析」文案缩短，窄窗口下不再拆行
  - 「按扩展名」表补齐「可视化」占比条列，与「按大类」表结构一致
  - 新增主题槽位 `on_accent` / `on_danger`，替换工具栏扫描按钮与两处删除按钮的硬编码白色文字（深色主题下扫描按钮对比度同步改善）
  - 清理 `widgets.rs` 死代码（`_format_thousands`、`painter_dot_color` 纯委托别名）
  - `cargo clippy --fix` + 手动修复 7 条风格告警（sync_panel 测试改结构体更新语法等），`--all-targets` 现零告警
  - **设置面板改造（U7）**：由悬浮 `egui::Window` 改为右侧可拖宽 `SidePanel`（默认 340、280-480 可调），
    不再覆盖 Tab 栏，也不再有「折叠成 ▶ 设置」的困惑态
  - **树形视图默认展开（U8）**：扫描完成后自动展开根与一级子目录（`seed_expanded_keys` 纯函数 + 3 个单测），
    首扫不再「只见根一行」；二次展开/折叠仍由用户控制
  - **字体信息移入设置面板（U9）**：状态栏不再常驻「Noto Sans SC …px」；设置面板字体行
    改为显示「字体：Noto Sans SC (内嵌) · 16px」，随缩放滑条实时更新
  - GUI 冒烟复验：扫描 Documents 后树形页根与一级目录自动展开、设置面板侧边停靠不遮 Tab 栏、状态栏无字体信息
- **修复对比页工具栏右侧按钮被挤出窗口**：路径框宽度改为先扣掉「两个浏览按钮 + 交换按钮 + 4 段间距」再对半分；「开始对比 / 同步…」移到「对比目标」行右侧，不再与算法选项争抢同一行宽度；新增布局计算与无头渲染测试
- **MFT 引擎修复非驻留属性列表读取失败的根因：卷设备句柄 `ReadFile` 要求长度为扇区倍数**
  - 诊断证据：所有失败读取的长度（如 15200、424、320 字节）均非 512 倍数，且偏移全部簇对齐；
    同一句柄按簇对齐长度连读 1.67 GB 的 $MFT 主体完全正常
  - `read_volume_span` 新增 `sector` 参数：偏移与长度均为扇区倍数时走原零拷贝快路径，
    否则整段补齐到扇区倍数读入临时缓冲后回填（额外一次内存拷贝，仅限属性列表等小块读取）
  - 修复后 `resolve_nonresident_attr_lists` 成功解析数从 15 提升到 5552，
    带非驻留属性列表的记录（>1 条 `FILE_NAME`、扩展属性、$MFT 等使用 `$ATTRIBUTE_LIST` 的记录）
    其扩展引用全部正确装配
  - 端到端验证：6.9 GiB 大文件（$MFT 记录 1231，属性列表分布 3 VCN）此前 MFT 引擎报 0 B，
    现在大小、扩展跨区 run 全部恢复正确，整目录口径与 Fs 引擎一致
- **`fs_scanner` 重写为 `rayon::scope` 结构化并发遍历**，移除 `jwalk` 依赖
  - 递归栈深度 O(1)，逐目录一次系统调用
  - 计数按 1024 条批量提交，避免每条目争抢同一条原子量
  - `MemoryMonitor` 改为加锁访问
  - 深度与树深度解耦
- **大小口径默认从 `meta.len()` 改为 `AllocationSize`**
  - 修复了原先 `GetCompressedFileSizeW` 对普通文件返回**文件长度**而非占用空间的问题
  - 默认输出与 `du` / TreeSize / WizTree 的口径一致
- **`detect_best_engine` 增加 MFT 权限预检**
  - 仅当卷为 NTFS **且** 当前进程能打开卷设备时才选择 MFT 引擎
  - 否则回落 Fs 引擎并输出 WARN——否则默认 `Auto` 会让所有非管理员用户扫描直接失败
- `is_ntfs_volume` 改用 `GetVolumeInformationW` 判定文件系统名
  - 读引导扇区需要管理员权限，不能用于「是不是 NTFS」的探测
- `ScanOptions` 新增 `apparent_size` 字段，默认 `false`（占用空间）
- **移除「环形图」（Sunburst）视图**
  - 删除 `gui/sunburst.rs` 及 `Tab::Sunburst` 全部枚举、渲染与徽标分支
  - GUI 顶部导航不再显示「环形图」Tab，Treemap 视图保留
- MSRV 提升至 Rust 1.80
- 重复文件扫描的哈希实现迁移至 `infrastructure/hashing.rs`，与目录对比共用同一套 BLAKE3 逻辑

### 修复

- **MFT 引擎在 NTFS 上完全不可用**（两个独立根因）
  - *根因 1：几何字段取自错误的结构偏移。* 代码按 MSDN 的
    `NTFS_VOLUME_DATA_BUFFER` 布局读取 `FSCTL_GET_NTFS_VOLUME_DATA`，但 Windows 11 上
    该布局对不上：`SectorsPerCluster@16` 实测为 `60891903`、`BytesPerSector@24` 为
    `29397102`，与真实的 `8` / `512` 完全不符，导致簇大小下溢、字节偏移变成 0，
    最终报 `MFT 字节偏移无效`。**改法**：几何信息改从 NTFS 引导扇区读取
    （字段偏移由 NTFS 格式规范固定、可自校验），FSCTL 只保留已验证正确的
    `MftValidDataLength@56` 与卷序列号；新增 `BootGeometry::decode_record_size`
    处理引导扇区 `0x40` 的双编码约定（正数 = 簇数，负数 = 2^(-v) 字节）。
  - *根因 2：使用目录句柄读取裸扇区。* 代码打开的是 `\\?\C:\`（Win32 目录路径），
    这种句柄只支持元数据类 `DeviceIoControl`，按字节偏移 `ReadFile` 直接返回
    `ERROR_INVALID_FUNCTION(1)`。MFT 直读必须使用卷设备路径 `\\.\C:`。
    **改法**：新增 `path_to_volume_device()` 与 `VolumeHandle::open()`；
    `ERROR_ACCESS_DENIED` 映射为专门的 `NtfsError::NeedAdministrator`，
    错误文案直接给出可操作建议（提权重跑或改用 `--engine fs`）。
- **枚举器无限重放目录内容**（内存暴涨至 25 GB）
  - `GetFileInformationByHandleEx` 返回的是 `BOOL` 而非写入字节数，原代码误当字节数，
    导致只解析 1 字节；`done` 标志又只在 `cursor >= filled` 分支检查，
    而记录链 terminator 会把游标归零后永远走不到该分支
  - 改用 `Option<usize>` 游标形态，沿 `NextEntryOffset` 链解析至 0
- **`follow_links = true` 时的死循环（挂死）风险**
  - 用 `canonicalize` 后的真实路径去重，闭环目录环检测
- **卷句柄泄漏**：`close_handle(HANDLE)` 改为 `VolumeHandle` newtype + `Drop`，
  解引用裸指针的 `unsafe` 收敛到 `VolumeHandle::open` 一处，
  错误分支不再需要手动关闭
- **树构建递归深度导致栈溢出（MFT/USN）**
  - GUI 扫描线程使用 `std::thread::Builder` 设置 `stack_size = 256 MB`
  - `mft_scanner::rebuild_tree` 与 `usn_scanner::build_tree_from_usn` 使用 `stacker::maybe_grow`（red_zone 64 KB，stack_size 256 MB）扩栈防护
  - 新增依赖 `stacker = "0.1"`
- **目录大小递归（工具函数）改为迭代 DFS，消除潜在栈溢出**（`app.rs::dir_size_recursive`）
- **MFT/USN 树构建在父指针环上无限递归导致内存暴涨（GUI 卡死，7 GB+ 持续增长）**
  - MFT 记录的 `$FILE_NAME` 父指针未经校验，损坏或硬链接数据可形成
    自引用 / `A→B→A` / 回指根的引用环；`build_recursive` 无环检测，
    无限递归不断分配 `FileNode`（`stacker::maybe_grow` 只防栈溢出，防不住堆分配）
  - 修复：`mft_scanner::rebuild_tree` 与 `usn_scanner::build_tree_from_usn`
    增加 visited 集合，同一记录号只允许建树一次，命中时 DEBUG 日志标明
  - 新增单元测试 `rebuild_tree_breaks_parent_cycles`（自引用 + 回指根数据）
- **MFT 直读引擎数据缺失/整树错位（CLI/GUI 双引擎口径对账修复，4 个根因）**
  - *根因 1：$MFT 多 extent 读取错误。* `$MFT` 在 NTFS 上由多个非连续
    extent 组成（实测本机 7 个 extent），旧实现按固定字节偏移一次连续读，
    89% 的“记录”读到的是其他数据区（1,636,608 条原始记录里只有 17.7 万条
    魔数合法）。**改法**：解析 `$MFT` 记录 0 的 `$DATA` runlist
    （mapping pairs，含符号扩展的 LCN 解码），按 extent 逐段读取按 VCN 装配。
    修复后有效记录从 178,430 → **1,343,567**（7.5 倍）。
  - *根因 2：MFT 记录号误读。* `FILE_RECORD_SEGMENT_HEADER` 头部没有记录号，
    旧代码把 0x2C-0x2F 当记录号读取，父子关系索引全错、子树展开失败。
    **改法**：记录号由调用方按 $MFT 块序号（chunk 索引）传参提供。
  - *根因 3：扫描根被忽略。* `rebuild_tree` 固定从卷根（记录 5）建树，
    扫描 `C:\Apps` 返回整卷数据。**改法**：沿路径逐级匹配目录名
    （Windows 大小写不敏感）定位扫描根记录号，仅构建该子树；
    根不在元数据中时报错回落 Fs 引擎而非返回整卷。
  - *根因 4：大小口径不一致。* MFT 之前取 `$DATA` 真实长度（逻辑长度），
    与 Fs 引擎默认的分配大小（占用空间）不对齐。**改法**：同时解析
    非驻留 `$DATA` 头 0x28（分配大小）与 0x30（真实长度），
    按 `--apparent-size` 选择，MFT/USN 与 Fs 口径一致。
  - 端到端对账（提权 CLI，`C:\Apps\baidu`）：
    文件数/目录数与 Fs 引擎完全一致（3,854 文件 / 351 目录）；
    大小差异 ~3%（MFT `$DATA` allocated 字段与 API AllocationSize
    在压缩/稀疏文件上的口径差，记录为后续调优项）。
- **`cargo build --release` 编译警告清零**
  - `egui::Stroke::new(1.0, ...)` 等 16 处浮点字面量补上显式 `f32` 类型，
    消除 `float_literal_f32_fallback` 警告
    （涉及 `theme.rs` / `widgets.rs` / `treemap.rs` / `sunburst.rs` /
    `render/trend.rs` / `render/dashboard.rs`；该警告在未来 Rust 版本将升级为硬错误）
- **GUI 全卷扫描慢 + 内存高（C:\ 扫描实测根因与修复）**
  - *CPU 争抢：解析被拖慢 65 倍。* 第一轮扫描完成后 GUI 的缓存计算线程
    （Dashboard 页含 `DuplicateService` 哈希）立即启动，与第二轮扫描共用
    全局 rayon 线程池：MFT 解析（纯内存）从 0.4s（`C:\Apps` 实测）被拖到
    25.6s，且哈希读盘与 MFT 读取争抢磁盘 I/O。**改法**：扫描运行期间
    `refresh_cache` 直接返回，不基于旧树启动计算（旧结果在扫描完成后
    因代次变化作废，本就是无效计算）。
  - *内存：大缓冲区持有到底。* 1.67 GB 的 MFT 原始缓冲区与 135 万条
    解析结果一直持有到 `scan()` 返回。**改法**：解析完成后立即
    `drop(raw_data)`，条目生成后立即 `drop(parsed_records)`，
    树构建阶段的常驻内存减少约 2 GB。
  - *重复文件哈希与扫描争抢线程池。* 重复缓存计算（blake3 快速/全量哈希）
    使用全局 rayon 线程池，与 MFT 扫描共享全部核心，磁盘 I/O 互相干扰。
    **改法**：`DuplicateService` 哈希阶段（Stage 3 快速哈希、Stage 5 全量
    哈希）迁移到低并发专用线程池（一半核心、最多 4 线程），扫描运行期间
    不再与 MFT 解析争抢资源。
- **MFT 引擎整卷统计虚增（约等于卷容量的一次性多算）**
  - `$BadClus`（MFT 记录 8，坏簇容器）的非驻留 `$DATA` 流 `$BAD` 的
    allocated/real size 字段恒等于**整卷容量**（本机 146.48 GiB），
    大小解析照常计入，导致 MFT 引擎扫描 `C:\` 总量虚增一整卷
    （245.48 GiB → 实际 99.00 GiB）。WizTree / Everything 等同类工具均排除该记录
  - **改法**：`ntfs_reader` 定义 `BAD_CLUS_RECORD` 常量与 `is_bad_clus()`，
    `parse_mft_record` / `parse_mft_record_mut` 的非驻留 `$DATA` 分支
    对记录 8 跳过大小解析；条目本身保留（树中显示 0 B，与其他元文件一致）
  - 提权复扫实测：总量 245.48 → **99.00 GiB**，
    与 Fs 引擎口径（106.73 GiB 含权限错误目录缺口）对齐
- **Dashboard 不再自动触发重复文件哈希（消除空闲态高频轮询空转）**
  - 之前 `refresh_cache` 在 Dashboard 页把「重复文件」哈希与快速聚合放进同一判定：
    整卷扫描后 `DuplicateService::scan` 全量内容哈希需数分钟，哈希未完导致
    `cache_computing` 恒真、UI 退化为 50ms 轮询空转（空闲 CPU 长期 24–63%），
    且「最大文件 / 最大目录 / 主要类型」等毫秒级洞察也被慢哈希阻塞、一直显示「计算中…」。
  - **改法**：把"是否触发重复文件计算"抽成纯函数 `compute_cache_plan`，
    其 `needs_dup` **仅由「重复文件」页触发**，Dashboard 不再自动算。
    快速聚合（TopN / 分类 / 大文件 / 可清理）与重复哈希走两条独立后台线程，
    互不覆盖、互不阻塞；`control_frame_rate` 仅当两路都收敛才回空闲。
  - Dashboard 的「重复文件」洞察行：未分析时显示
    「未分析（切换到「重复文件」页）」引导，而非整行消失。
  - 新增单元测试 `dashboard_fast_plan_ignores_duplicates` 守护该契约：
    若有人把 duplicates 重新塞回 Dashboard 触发条件，测试立即失败。
- **GUI「大文件」页崩溃退出（路径截断切在多字节字符中间）**
  - `render/topn.rs` 用字节索引截断路径：`&entry.path[len-77..]`。
    路径含中文时 `len-77` 可能落在某个 UTF-8 字符内部
    （实测 `start byte index 92 is not a char boundary; it is inside '快'`），
    切片直接 panic，线程 1 崩溃导致程序退出
  - **改法**：从 `len-77` 起用 `is_char_boundary` 向后对齐到最近的合法字符边界再切片；
    起点最多推进到 `len`（恒为边界），不会越界。全项目仅此一处存在同类风险
  - 截断逻辑抽为纯函数 `shorten_path_tail`，新增 4 个单元测试覆盖短路径、
    长 ASCII、长中文路径不 panic 与多字节边界对齐

### 已知问题

- **MFT 数据读取路径尚未端到端验证。** NTFS 直读 MFT 需要管理员权限，
  当前开发环境不在 Administrators 组内，`\\.\C:` / `$MFT` / `$Boot` 均返回
  `ERROR_ACCESS_DENIED`，无法提权。已验证的是引导扇区解析（6 个纯函数单元测试）、
  路径构造、权限预检、错误映射与引擎回落；`read_mft_raw → parse_mft_records →
  build_tree` 这条链仍需在管理员会话下与 Fs 引擎对账。
- 代码层 lint 已清零：`cargo clippy --all-targets` 除 glutin/winit 上游
  future-incompat 提示外无任何代码警告（历史遗留的 66 条 `ntfs_reader` /
  `scan_engine` 可派生项已在本轮一并清理）。
- **实时 GUI 真机复验受当前沙箱策略限制**：应用读取系统主题会触发被禁用的
  `reg.exe`，无法在本会话启动窗口截屏目视。逻辑修复由单元 / 集成测试覆盖
  （`cargo test` 全绿），卷级对账、Treemap、设置等视觉项已在策略允许时段的
  前序会话完成截图验证。

### 性能

release 构建，热缓存，单次运行：

| 目录 | 文件数 | 耗时 | 吞吐 | 峰值内存 |
|---|---:|---:|---:|---:|
| `C:/Users/adm/.cargo/registry` | 60,195 | 709 ms | 84,901 文件/s | 77.6 MB |
| `C:/Program Files` | 61,394 | 558 ms | 110,025 文件/s | — |
| `D:/19-Training/Rust` | 75,893 | 698 ms | 108,729 文件/s | — |
| `C:/Windows/System32` | 14,551 | 342 ms | 42,546 文件/s | 24.8 MB |

正确性交叉验证（`registry`，独立基准为 PowerShell）：

| 指标 | 基准 | treesize |
|---|---:|---:|
| 逻辑长度总和 | 1,960,803,267 | 1,960,803,267 |
| 文件数 | 60,195 | 60,195 |
| 目录数 | 13,750 | 13,750 |

分配大小总和为 2,064,691,288 字节，比逻辑长度高 5.30%（簇对齐开销）。

## [0.1.0] - 初始版本

- 树形目录 + Treemap 磁盘占用分析
- 多维度报表、文件分类统计、重复文件扫描
- CLI 与 GUI 双模式运行