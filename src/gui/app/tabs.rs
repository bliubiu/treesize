//! 导航 Tab 定义与排序枚举（从 app.rs 拆出，纯类型定义，无逻辑）

/// 顶部导航 Tab
#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Tab {
    Dashboard,
    Tree,
    Treemap,
    TopFiles,
    Classify,
    Duplicates,
    Waste,
    Trend,
    Collect,
    Compare,
}

impl Tab {
    pub(super) fn label(self) -> &'static str {
        match self {
            Tab::Dashboard => "概览",
            Tab::Tree => "树形",
            Tab::Treemap => "Treemap",
            Tab::TopFiles => "大文件",
            Tab::Classify => "分类",
            Tab::Duplicates => "重复",
            Tab::Waste => "浪费",
            Tab::Trend => "趋势",
            Tab::Collect => "收集",
            Tab::Compare => "对比",
        }
    }

    /// 导航分组索引（用于视觉分区）
    pub(super) fn group(self) -> usize {
        match self {
            Tab::Dashboard | Tab::Tree | Tab::Treemap => 0,
            Tab::TopFiles | Tab::Classify | Tab::Trend => 1,
            Tab::Duplicates | Tab::Waste | Tab::Collect | Tab::Compare => 2,
        }
    }
}

/// 各导航分组的标签文本
pub(super) const TAB_GROUP_LABELS: [&str; 3] = ["核心视图", "数据分析", "维护管理"];

/// 大文件页排序维度（render/topn 通过 `crate::gui::app` 路径引用）
#[derive(Clone)]
pub(crate) enum TopFilesSortBy {
    SizeDesc,
    SizeAsc,
    NameAsc,
    NameDesc,
    PercentDesc,
    PercentAsc,
    CategoryAsc,
    CategoryDesc,
    ModifiedDesc,
    ModifiedAsc,
}

impl TopFilesSortBy {
    pub(crate) fn toggle(&self) -> Self {
        match self {
            Self::SizeDesc => Self::SizeAsc,
            Self::SizeAsc => Self::SizeDesc,
            Self::NameAsc => Self::NameDesc,
            Self::NameDesc => Self::NameAsc,
            Self::PercentDesc => Self::PercentAsc,
            Self::PercentAsc => Self::PercentDesc,
            Self::CategoryAsc => Self::CategoryDesc,
            Self::CategoryDesc => Self::CategoryAsc,
            Self::ModifiedDesc => Self::ModifiedAsc,
            Self::ModifiedAsc => Self::ModifiedDesc,
        }
    }

    pub(crate) fn is_asc(&self) -> bool {
        matches!(
            self,
            Self::SizeAsc | Self::NameAsc | Self::PercentAsc | Self::CategoryAsc | Self::ModifiedAsc
        )
    }

    pub(crate) fn column(&self) -> &'static str {
        match self {
            Self::SizeDesc | Self::SizeAsc => "size",
            Self::NameAsc | Self::NameDesc => "name",
            Self::PercentDesc | Self::PercentAsc => "percent",
            Self::CategoryAsc | Self::CategoryDesc => "category",
            Self::ModifiedDesc | Self::ModifiedAsc => "modified",
        }
    }

    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::SizeDesc => "大小 ↓",
            Self::SizeAsc => "大小 ↑",
            Self::NameAsc => "名称 ↑",
            Self::NameDesc => "名称 ↓",
            Self::PercentDesc => "占比 ↓",
            Self::PercentAsc => "占比 ↑",
            Self::CategoryAsc => "类别 ↑",
            Self::CategoryDesc => "类别 ↓",
            Self::ModifiedDesc => "修改时间 ↓",
            Self::ModifiedAsc => "修改时间 ↑",
        }
    }
}
