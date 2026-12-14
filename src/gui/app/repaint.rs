//! 帧调度决策（从 app.rs 拆出的纯函数 + 测试）

/// 帧调度决策：由「扫描/计算是否进行中」及上一帧状态推导本帧是否请求重绘。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RepaintDecision {
    /// 无需主动请求，交给 egui 的交互驱动（空闲不空转）
    Idle,
    /// 立即重绘：刷新扫描进度，或收敛刚结束的最终状态
    Now,
    /// 低频轮询：等待后台聚合计算结果
    Poll,
}

pub(super) fn repaint_decision(running: bool, computing: bool, prev_running: bool, prev_computing: bool) -> RepaintDecision {
    if running {
        RepaintDecision::Now
    } else if computing {
        RepaintDecision::Poll
    } else if prev_running || prev_computing {
        // 上一帧还在忙、这一帧已空闲：补一帧把最终结果绘制出来
        RepaintDecision::Now
    } else {
        RepaintDecision::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repaint_stays_idle_when_nothing_is_running() {
        assert_eq!(repaint_decision(false, false, false, false), RepaintDecision::Idle);
    }

    #[test]
    fn repaint_requests_every_frame_while_scanning() {
        assert_eq!(repaint_decision(true, false, false, false), RepaintDecision::Now);
        assert_eq!(repaint_decision(true, true, true, false), RepaintDecision::Now);
    }

    #[test]
    fn repaint_polls_while_background_compute_is_running() {
        assert_eq!(repaint_decision(false, true, false, true), RepaintDecision::Poll);
        // 扫描中优先于计算，保持进度实时刷新
        assert_eq!(repaint_decision(true, true, true, true), RepaintDecision::Now);
    }

    #[test]
    fn repaint_converges_once_then_goes_idle() {
        assert_eq!(repaint_decision(false, false, true, false), RepaintDecision::Now);
        assert_eq!(repaint_decision(false, false, false, true), RepaintDecision::Now);
        // 收敛帧之后不再持续请求，否则就是原来的 30fps 空转
        assert_eq!(repaint_decision(false, false, false, false), RepaintDecision::Idle);
    }
}
