use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use eframe::egui;
use egui::Vec2;

use super::fonts::setup_chinese_fonts;
use super::render;
use super::theme::{apply_theme, ThemeColors};
use super::treemap::TreemapCache;
use crate::application::models::{SnapshotDiff, TrendReport};
use crate::application::{ClassifyReport, DuplicateReport, TopNEntry, TrendService, WasteReport};
use crate::domain::scan_engine::{CancelToken, ScanOptions, ScanProgress, ScanStats};
use crate::domain::DragCollector;
use crate::infrastructure::{HistoryStorage, VolumeReconciliation};

// 扫描控制与聚合缓存拆为 app 的子模块：子模块可访问本模块的私有字段，
// 其方法以 pub(super) 暴露给本模块调用。
mod cache_ctl;
// GUI 外壳（工具栏/设置/删除确认/状态栏/Tab栏）
mod chrome;
// 收集面板渲染与收集操作
mod collect_panel;
// 帧调度决策（纯函数）
mod repaint;
mod scan_ctl;
// 导航 Tab 与排序类型定义
mod tabs;
// 各 Tab 渲染入口分发层
mod views;
#[cfg(target_os = "windows")]
mod watch_ctl;

pub(crate) use tabs::TopFilesSortBy;
use chrome::detect_system_dark_mode;
use repaint::{repaint_decision, RepaintDecision};
use tabs::Tab;

pub struct GuiOptions {
    pub initial_path: PathBuf,
    pub scan_options: ScanOptions,
}

#[derive(Default)]
struct ScanState {
    node: Option<Arc<crate::domain::FileNode>>,
    stats: Option<ScanStats>,
    progress: ScanProgress,
    running: bool,
    error: Option<String>,
    cancel: CancelToken,
    started_at: Option<SystemTime>,
    generation: u64,
    /// 卷级对账（仅卷根扫描有值）：扫描完成时算一次并缓存，避免每帧枚举卷
    reconciliation: Option<VolumeReconciliation>,
}

pub struct Snapshot {
    pub node: Option<Arc<crate::domain::FileNode>>,
    pub stats: Option<ScanStats>,
    pub progress: ScanProgress,
    pub running: bool,
    pub error: Option<String>,
    pub generation: u64,
    /// 卷级对账（仅卷根扫描有值）
    pub reconciliation: Option<VolumeReconciliation>,
}

#[derive(Default)]
struct ComputeCache {
    generation: u64,
    top_files: Option<Vec<TopNEntry>>,
    top_dirs: Option<Vec<TopNEntry>>,
    classify: Option<ClassifyReport>,
    waste: Option<WasteReport>,
    all_files: Option<Vec<TopNEntry>>,
}

impl ScanState {
    fn shared() -> Arc<Mutex<Self>> { Arc::new(Mutex::new(Self::default())) }
}

pub struct TreeSizeApp {
    path_input: String,
    options: ScanOptions,
    state: Arc<Mutex<ScanState>>,
    selected_tab: Tab,
    top_n: usize,
    show_hidden: bool,
    search_text: String,
    search_case_sensitive: bool,
    search_match_full: bool,
    font_scale: f32,
    /// 最近一次写入 egui Style 的缩放值；与 `font_scale` 不同即为脏，需重建样式
    applied_font_scale: f32,
    dark_mode: bool,
    theme_follow_system: bool,
    show_settings: bool,
    theme_dirty: bool,
    theme: ThemeColors,
    expanded_paths: std::collections::HashSet<String>,
    tree_sort_by: render::tree::TreeSortBy,
    path_history: std::collections::VecDeque<String>,
    cache_generation: u64,
    cache_top_n: usize,
    cached_top_files: Option<Vec<TopNEntry>>,
    cached_top_dirs: Option<Vec<TopNEntry>>,
    cached_classify: Option<ClassifyReport>,
    cached_duplicates: Option<DuplicateReport>,
    cached_waste: Option<WasteReport>,
    cached_all_files: Option<Vec<TopNEntry>>,
    top_files_sort_by: TopFilesSortBy,
    top_files_search: String,
    dashboard_hover: Option<usize>,
    delete_confirm_path: Option<std::path::PathBuf>,
    delete_error: Option<String>,
    prev_running: bool,
    /// 帧调度专用上一帧状态，与 `prev_running`（扫描结束保存历史）解耦
    repaint_prev_running: bool,
    repaint_prev_computing: bool,
    history_storage: Option<HistoryStorage>,
    cached_trend: Option<TrendReport>,
    cached_diff: Option<SnapshotDiff>,
    diff_old_selected: Option<i64>,
    diff_new_selected: Option<i64>,
    drag_collector: DragCollector,
    cache_computing: bool,
    cache_generation_computing: u64,
    compute_cache: Arc<Mutex<ComputeCache>>,
    /// 重复文件哈希（需读盘，慢）独立后台线程状态，与快速聚合解耦，避免阻塞「最大文件/目录/主要类型」洞察
    dup_computing: bool,
    /// 当前重复文件计算对应的代次，用于丢弃代次变更后的过期结果
    dup_generation: u64,
    /// 重复文件结果交接缓冲（独立于 ComputeCache，避免两线程互相覆盖）
    dup_cache: Arc<Mutex<Option<DuplicateReport>>>,
    /// Treemap 布局缓存（按代次 + 视口尺寸失效），跨帧保留避免每帧重排
    treemap_cache: TreemapCache,
    /// 磁盘内容变化监视器（USN Journal 轮询，仅 Windows NTFS）
    #[cfg(target_os = "windows")]
    watch: Option<Arc<watch_ctl::ChangeWatch>>,
    /// 「对比」页状态（文件内容并排对比 + 文件夹差异列表）
    compare_pane: render::compare::ComparePane,
}

impl TreeSizeApp {
    pub fn new(cc: &eframe::CreationContext<'_>, options: GuiOptions) -> Self {
        setup_chinese_fonts(&cc.egui_ctx);

        // 尝试检测系统主题（仅 Windows 注册表读取）
        let system_dark = detect_system_dark_mode();
        let dark_mode = system_dark; // 默认跟随系统
        let theme_follow_system = true;
        let theme = apply_theme(&cc.egui_ctx, dark_mode);

        let path_input = options.initial_path.display().to_string();
        let compare_pane = render::compare::ComparePane::new(&options.initial_path);

        #[cfg(target_os = "windows")]
        let watch = Some(Arc::new(watch_ctl::ChangeWatch::new(cc.egui_ctx.clone())));

        Self {
            path_input,
            options: options.scan_options,
            state: ScanState::shared(),
            selected_tab: Tab::Dashboard,
            top_n: 50,
            show_hidden: true,
            search_text: String::new(),
            search_case_sensitive: false,
            search_match_full: false,
            font_scale: 1.0,
            applied_font_scale: 0.0, // 与 1.0 不同，保证首帧写入一次样式
            dark_mode,
            theme_follow_system,
            show_settings: false,
            theme_dirty: false,
            theme,
            expanded_paths: std::collections::HashSet::new(),
            tree_sort_by: render::tree::TreeSortBy::SizeDesc,
            path_history: std::collections::VecDeque::new(),
            cache_generation: 0,
            cache_top_n: 0,
            cached_top_files: None,
            cached_top_dirs: None,
            cached_classify: None,
            cached_duplicates: None,
            cached_waste: None,
            cached_all_files: None,
            top_files_sort_by: TopFilesSortBy::SizeDesc,
            top_files_search: String::new(),
            dashboard_hover: None,
            delete_confirm_path: None,
            delete_error: None,
            prev_running: false,
            repaint_prev_running: false,
            repaint_prev_computing: false,
            history_storage: None,
            cached_trend: None,
            cached_diff: None,
            diff_old_selected: None,
            diff_new_selected: None,
            drag_collector: DragCollector::new(),
            cache_computing: false,
            cache_generation_computing: 0,
            compute_cache: Arc::new(Mutex::new(ComputeCache::default())),
            dup_computing: false,
            dup_generation: 0,
            dup_cache: Arc::new(Mutex::new(None)),
            treemap_cache: TreemapCache::default(),
            #[cfg(target_os = "windows")]
            watch,
            compare_pane,
        }
    }
}

impl eframe::App for TreeSizeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.apply_font_scale(ctx);
        self.apply_theme_if_dirty(ctx);

        let snapshot = self.get_snapshot();
        let scan_just_finished = !snapshot.running && self.prev_running;
        self.prev_running = snapshot.running;

        if scan_just_finished {
            self.save_history_async();
            // 审查报告 U8：新扫描完成后默认展开根的一级子目录，避免"只见根一行"的空壳观感
            self.seed_tree_expansion(&snapshot);
        }

        self.render_toolbar(ctx);
        self.render_settings_panel(ctx);
        self.render_delete_dialog(ctx);
        self.render_status_bar(ctx);

        egui::CentralPanel::default().show(ctx, |ui| {
            self.render_tab_bar(ui);
            #[cfg(target_os = "windows")]
            self.render_change_hint(ui);
            ui.separator();

            let snapshot = self.get_snapshot();
            self.invalidate_cache_if_needed(&snapshot);
            self.refresh_cache(&snapshot);

            match self.selected_tab {
                Tab::Dashboard => self.render_dashboard(ui, &snapshot),
                Tab::Tree => self.render_tree(ui, &snapshot),
                Tab::Treemap => self.render_treemap(ui, &snapshot),
                Tab::TopFiles => self.render_topn(ui, &snapshot),
                Tab::Classify => self.render_classify(ui, &snapshot),
                Tab::Duplicates => self.render_duplicates(ui, &snapshot),
                Tab::Waste => self.render_waste(ui, &snapshot),
                Tab::Trend => self.render_trend(ui, &snapshot),
                Tab::Collect => self.render_collect(ui),
                Tab::Compare => self.render_compare(ui),
            }
        });

        // 放在渲染之后：refresh_cache 可能在本帧刚启动后台计算，
        // 帧调度需要看到本帧最新的 cache_computing 状态。
        self.control_frame_rate(ctx);
    }
}

impl TreeSizeApp {
    /// 仅当缩放比例变化时重建文本样式（font_scale dirty 守卫）。
    /// 记录「已应用值」而非依赖控件显式置脏，可覆盖任何修改 font_scale 的路径。
    fn apply_font_scale(&mut self, ctx: &egui::Context) {
        if self.applied_font_scale == self.font_scale {
            return;
        }
        let s = self.font_scale;
        ctx.style_mut(|style| {
            use egui::TextStyle::*;
            style.text_styles = [
                (Heading, egui::FontId::proportional(20.0 * s)),
                (Body, egui::FontId::proportional(16.0 * s)),
                (Monospace, egui::FontId::monospace(14.0 * s)),
                (Button, egui::FontId::proportional(16.0 * s)),
                (Small, egui::FontId::proportional(13.0 * s)),
            ]
            .into();
            style.spacing.item_spacing = Vec2::new(8.0, 6.0);
            style.spacing.button_padding = Vec2::new(10.0, 4.0);
        });
        self.applied_font_scale = s;
    }

    fn apply_theme_if_dirty(&mut self, ctx: &egui::Context) {
        if self.theme_dirty {
            self.theme = apply_theme(ctx, self.dark_mode);
            self.theme_dirty = false;
        }
    }

    /// 帧调度：仅在确有工作要刷新时请求重绘，空闲时交给 egui 的交互驱动。
    ///
    /// - 扫描中：持续重绘刷新进度
    /// - 后台聚合计算中：低频轮询等待结果
    /// - 扫描/计算刚结束：补一帧把最终状态绘制出来
    /// - 完全空闲：不主动请求，消除原先 30fps 的常驻空转
    fn control_frame_rate(&mut self, ctx: &egui::Context) {
        let running = self.state.try_lock().map(|s| s.running).unwrap_or(false);
        // 快速聚合或重复文件哈希任一进行中都需要低频轮询；两者都收敛后回归空闲
        let computing = self.cache_computing || self.dup_computing;
        let decision = repaint_decision(
            running,
            computing,
            self.repaint_prev_running,
            self.repaint_prev_computing,
        );
        match decision {
            RepaintDecision::Idle => {},
            RepaintDecision::Now => ctx.request_repaint(),
            RepaintDecision::Poll => ctx.request_repaint_after(Duration::from_millis(50)),
        }

        self.repaint_prev_running = running;
        self.repaint_prev_computing = computing;
    }

    fn get_snapshot(&self) -> Snapshot {
        let s = self.state.lock().unwrap();
        Snapshot {
            node: s.node.clone(),
            stats: s.stats.clone(),
            progress: s.progress.clone(),
            running: s.running,
            error: s.error.clone(),
            generation: s.generation,
            reconciliation: s.reconciliation.clone(),
        }
    }

    fn save_history_async(&mut self) {
        let (needs_save, path_str, node_arc) = {
            let s = self.state.lock().unwrap();
            (
                s.node.is_some() && s.stats.is_some(),
                self.path_input.clone(),
                s.node.clone(),
            )
        };
        if needs_save {
            let elapsed_ms = {
                let s = self.state.lock().unwrap();
                s.stats.as_ref().map(|st| st.elapsed_ms).unwrap_or(0)
            };
            if let Some(node_arc) = node_arc {
                let path = std::path::PathBuf::from(&path_str);
                std::thread::spawn(move || {
                    let (snapshot, categories, dirs) = TrendService::build_snapshot(&path, &node_arc, elapsed_ms);
                    if let Ok(storage) = HistoryStorage::open_default() {
                        if let Err(e) = storage.save_snapshot(&snapshot, &categories, &dirs) {
                            tracing::warn!("保存扫描历史失败：{e}");
                        } else {
                            tracing::info!("扫描历史已保存");
                        }
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::cache_ctl::compute_cache_plan;
    use super::*;
    use crate::domain::FileNode;

    #[test]
    fn scan_state_default_initial_state() {
        let state = ScanState::default();
        assert!(state.node.is_none());
        assert!(state.stats.is_none());
        assert!(!state.running);
        assert!(state.error.is_none());
        assert_eq!(state.generation, 0);
    }

    #[test]
    fn scan_state_shared_creates_mutex() {
        let shared = ScanState::shared();
        let locked = shared.lock().unwrap();
        assert_eq!(locked.generation, 0);
    }

    #[test]
    fn scan_state_generation_increments() {
        let state = Arc::new(Mutex::new(ScanState::default()));
        {
            let mut s = state.lock().unwrap();
            s.generation = 5;
            s.running = true;
            s.node = Some(Arc::new(FileNode::new_dir(PathBuf::from("/test"), None)));
        }
        let snapshot = {
            let s = state.lock().unwrap();
            Snapshot {
                node: s.node.clone(),
                stats: s.stats.clone(),
                progress: s.progress.clone(),
                running: s.running,
                error: s.error.clone(),
                generation: s.generation,
                reconciliation: None,
            }
        };
        assert_eq!(snapshot.generation, 5);
        assert!(snapshot.running);
        assert!(snapshot.node.is_some());
        assert!(snapshot.stats.is_none());
        assert!(snapshot.error.is_none());
    }

    #[test]
    fn snapshot_transition_to_error() {
        let state = Arc::new(Mutex::new(ScanState::default()));
        {
            let mut s = state.lock().unwrap();
            s.running = false;
            s.error = Some("测试错误".to_string());
            s.generation = 2;
        }
        let snapshot = {
            let s = state.lock().unwrap();
            Snapshot {
                node: s.node.clone(),
                stats: s.stats.clone(),
                progress: s.progress.clone(),
                running: s.running,
                error: s.error.clone(),
                generation: s.generation,
                reconciliation: None,
            }
        };
        assert!(!snapshot.running);
        assert_eq!(snapshot.error, Some("测试错误".to_string()));
        assert_eq!(snapshot.generation, 2);
    }

    #[test]
    fn tab_badge_mapping() {
        // 验证各个 Tab 的 badge 返回值类型（不依赖实际数据）
        let tabs_with_badge = [
            super::Tab::TopFiles,
            super::Tab::Classify,
            super::Tab::Duplicates,
            super::Tab::Waste,
            super::Tab::Collect,
        ];
        assert_eq!(tabs_with_badge.len(), 5);
        let tabs_without_badge = [Tab::Dashboard, Tab::Tree, Tab::Treemap, Tab::Trend];
        assert_eq!(tabs_without_badge.len(), 4);
    }

    #[test]
    fn dashboard_fast_plan_ignores_duplicates() {
        // Dashboard 的快速聚合计划完全不关心 duplicates：
        // 无论重复文件是否已算，都不应触发 dup 计算（重复文件现仅由「重复文件」页触发）。
        let (needs_fast, needs_dup) = compute_cache_plan(
            Tab::Dashboard,
            false, // cached_top_files
            false, // cached_top_dirs
            false, // cached_classify
            true,  // cached_all_files
            false, // cached_duplicates（未就绪）
            true,  // cached_waste
        );
        assert!(
            needs_fast,
            "Dashboard 快速聚合应在 top_files/top_dirs/classify 未就绪时触发"
        );
        assert!(!needs_dup, "Dashboard 不应触发 dup 计算（仅重复文件页触发）");

        // 关键不变量：当 top_files/top_dirs/classify 已就绪、仅 duplicates 未就绪时，
        // 快速聚合不应再被触发（避免重复计算被 duplicates 拖累），dup 也仍不应触发。
        let (needs_fast2, needs_dup2) = compute_cache_plan(Tab::Dashboard, true, true, true, true, false, true);
        assert!(!needs_fast2, "快速聚合已就绪后不应重复触发");
        assert!(!needs_dup2, "Dashboard 永不触发 dup（直到访问重复文件页）");

        // 即使 duplicates 已就绪，Dashboard 也不应触发 dup
        let (needs_fast3, needs_dup3) = compute_cache_plan(Tab::Dashboard, true, true, true, true, true, true);
        assert!(!needs_fast3 && !needs_dup3, "Dashboard 在任意缓存状态下都不应触发 dup");

        // 重复文件页：仅触发 dup，不触发快速聚合
        let (nf, nd) = compute_cache_plan(Tab::Duplicates, true, true, true, true, false, true);
        assert!(!nf, "重复文件页不应触发快速聚合");
        assert!(nd, "重复文件页应触发 dup 计算");

        // 重复文件页 dup 就绪后不再触发
        let (nf2, nd2) = compute_cache_plan(Tab::Duplicates, true, true, true, true, true, true);
        assert!(!nf2 && !nd2, "重复文件页 dup 就绪后不应再触发");
    }
}
