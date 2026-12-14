//! 各 Tab 渲染入口的分发层：薄委托到 render/* 模块（从 app.rs 拆出，纯搬移）

use super::super::widgets::render_empty_state;
use super::super::render;
use super::super::treemap::TreemapView;
use super::{Snapshot, TreeSizeApp};
use crate::infrastructure::HistoryStorage;

impl TreeSizeApp {
    pub(super) fn render_dashboard(&mut self, ui: &mut egui::Ui, state: &Snapshot) {
        render::dashboard::render_dashboard(
            ui,
            state,
            &self.theme,
            &mut self.dashboard_hover,
            &self.cached_top_files,
            &self.cached_top_dirs,
            &self.cached_duplicates,
            &self.cached_classify,
        );
    }

    pub(super) fn render_tree(&mut self, ui: &mut egui::Ui, state: &Snapshot) {
        if state.node.is_none() {
            render_empty_state(ui, &self.theme, "尚未扫描", "在上方输入路径，或选择目录后开始");
            return;
        }
        let node = state.node.as_ref().unwrap();

        render::tree::render_tree_panel(
            ui,
            node,
            &self.theme,
            &mut self.expanded_paths,
            &mut self.tree_sort_by,
            self.show_hidden,
            &self.search_text,
            self.search_case_sensitive,
            self.search_match_full,
            &mut self.delete_confirm_path,
        );
    }

    pub(super) fn render_treemap(&mut self, ui: &mut egui::Ui, state: &Snapshot) {
        if state.node.is_none() {
            render_empty_state(ui, &self.theme, "尚未扫描", "在上方输入路径，或点击「选择」目录后开始");
            return;
        }
        let node = state.node.as_ref().unwrap();
        TreemapView::show(ui, node, &self.theme, &mut self.treemap_cache, state.generation);
    }

    pub(super) fn render_trend(&mut self, ui: &mut egui::Ui, state: &Snapshot) {
        let scan_path = state
            .node
            .as_ref()
            .map(|n| n.path.to_string_lossy().to_string())
            .unwrap_or_else(|| self.path_input.clone());

        if self.history_storage.is_none() {
            self.history_storage = HistoryStorage::open_default().ok();
        }
        if self.cached_trend.is_none() {
            if let Some(ref storage) = self.history_storage {
                self.cached_trend = storage.get_trend(&scan_path).ok();
            }
        }

        let trend = match self.cached_trend.clone() {
            Some(t) => t,
            None => {
                render_empty_state(
                    ui,
                    &self.theme,
                    "暂无扫描历史",
                    "执行扫描后自动保存历史记录，或使用 CLI 的 --history-save 参数",
                );
                return;
            },
        };

        render::trend::render_trend_panel(ui, &trend, &self.theme);
        ui.add_space(8.0);
        render::trend::render_snapshot_diff_panel(
            ui,
            &trend,
            &self.theme,
            &mut self.diff_old_selected,
            &mut self.diff_new_selected,
            &mut self.cached_diff,
            &self.history_storage,
        );
    }

    pub(super) fn render_topn(&mut self, ui: &mut egui::Ui, state: &Snapshot) {
        if let Some(action) = render::topn::render_topn(
            ui,
            state,
            &self.theme,
            &mut self.top_files_search,
            &mut self.top_n,
            &mut self.top_files_sort_by,
            &self.cached_all_files,
        ) {
            if self.top_files_sort_by.column() == action.column() {
                self.top_files_sort_by = self.top_files_sort_by.toggle();
            } else {
                self.top_files_sort_by = action;
            }
        }
    }

    pub(super) fn render_classify(&self, ui: &mut egui::Ui, state: &Snapshot) {
        render::classify::render_classify(ui, state, &self.theme, &self.cached_classify);
    }

    pub(super) fn render_duplicates(&self, ui: &mut egui::Ui, state: &Snapshot) {
        render::duplicates::render_duplicates(ui, state, &self.theme, &self.cached_duplicates);
    }

    pub(super) fn render_waste(&self, ui: &mut egui::Ui, state: &Snapshot) {
        render::waste::render_waste(ui, state, &self.theme, &self.cached_waste);
    }

    pub(super) fn render_compare(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        render::compare::render_compare(ui, &ctx, &mut self.compare_pane, &self.theme);
    }

}

