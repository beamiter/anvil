//! Owner-scoped task cues. A pose on its own is never a receipt.
use super::{live::set_eyes, sample_live};
use crate::{
    atlas::{Cell, Frame, Ink, Layer, Motion, Pose, Request, Skin},
    TaskStatus,
};

/// The renderer's neutral mood key is useful to diagnostics, not a
/// second status for a screen reader. Keep the semantic label borrowed.
pub fn display_label(frame: &Frame) -> &str {
    frame
        .accessible_label
        .strip_suffix(" · neutral")
        .unwrap_or(&frame.accessible_label)
}

pub fn work_label(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Running => "任务运行中",
        TaskStatus::NeedsReview => "等待你审阅",
        TaskStatus::Failed => "任务失败",
        TaskStatus::Succeeded => "任务已成功",
        TaskStatus::Unknown => "结果未确认",
    }
}

/// A failure can remain current for hours. Settle on the original guard
/// posture after two showers in Full or one slower shower in Calm. Only
/// the art clock stops. The owner keeps the receipt until the fact changes.
pub(super) fn settle_guard(mut request: Request) -> Request {
    if request.pose == Pose::GuardFailure {
        let cycle = request.pose.durations().iter().sum::<u64>();
        let scale = if request.skin == Skin::Night { 2 } else { 1 };
        if request.elapsed_ms >= cycle * scale {
            request.motion = Motion::Static;
        }
    }
    request
}

/// The margin at the left of the wide portrait is outside the body.
/// A folded sheet is drawn only for an actual pending review.
fn review_sheet(frame: &mut Frame) {
    for (y, text) in [".-.", "|=|", "|?|", "'-'"].into_iter().enumerate() {
        let at = (8 + y) * frame.width + 1;
        for (cell, glyph) in frame.cells[at..].iter_mut().zip(text.chars()) {
            debug_assert_eq!(cell.glyph, ' ');
            *cell = Cell {
                glyph,
                ink: Ink::Effect,
                layer: Layer::Effect,
            };
        }
    }
}

/// Only a negotiated, matching hint adds a status badge. The face, marker
/// and label have one owner and occupy the existing 40 x 22 body.
pub fn sample_resident(request: Request, work: Option<TaskStatus>) -> Option<Frame> {
    let mut request = settle_guard(request);
    let Some(status) = work.filter(|status| status.matches_pose(request.pose.key())) else {
        let mut frame = visible_action(request)?;
        // Commands, gestures and handoffs can all select the same atlas pose.
        if matches!(
            request.pose,
            Pose::LookAt | Pose::CelebrateBriefly | Pose::GuardFailure
        ) {
            frame.accessible_label = resident_label(request, None);
        }
        return Some(frame);
    };
    let original = request;
    if request.pose == Pose::LookAt {
        // An acknowledged watch holds its gaze. The marker owns its cadence.
        request.motion = Motion::Static;
        if status == TaskStatus::NeedsReview {
            // The running and review facts share the wire pose. Look back at
            // the user instead of pointing at a target while awaiting review.
            request.pose = Pose::Idle;
            request.mood = crate::atlas::Mood::Neutral;
        }
    }
    let mut frame = visible_action(request)?;
    if status == TaskStatus::NeedsReview {
        set_eyes(&mut frame, 'O');
        review_sheet(&mut frame);
    }
    let badge = work_badge(original, status, &mut frame);
    for (cell, glyph) in frame.cells[frame.width + 1..].iter_mut().zip(badge.chars()) {
        debug_assert_eq!(cell.glyph, ' ');
        *cell = Cell {
            glyph,
            ink: Ink::Effect,
            layer: Layer::Effect,
        };
    }
    frame.accessible_label = resident_label(original, Some(status));
    Some(frame)
}

/// Some atlas poses have repeated holds. Preserve the authored cells and
/// durations, but only request a wake when the visible drawing will change.
/// Stardust particles and the floating ghost can change at every boundary.
fn visible_action(request: Request) -> Option<Frame> {
    let mut frame = sample_live(request)?;
    if request.pose.is_looping() || request.reduced_motion || request.motion == Motion::Static {
        return Some(frame);
    }
    let steps = request.pose.durations();
    if frame.frame_index + 1 == steps.len() {
        frame.next_frame_in_ms = None;
    }
    if request.skin == Skin::Stardust
        || (request.skin == Skin::Ghost && request.motion == Motion::Full)
    {
        return Some(frame);
    }
    let settled_at = match request.pose {
        Pose::Blink => Some(2),
        Pose::Sit | Pose::Peek => Some(1),
        Pose::LookAt => Some(0),
        _ => None,
    };
    if let Some(i) = settled_at.filter(|i| *i <= frame.frame_index) {
        frame.frame_index = i;
        frame.next_frame_in_ms = None;
    }
    if request.pose == Pose::Stretch && matches!(frame.frame_index, 1 | 2) {
        let scale = if request.skin == Skin::Night { 2 } else { 1 }
            * if request.motion == Motion::Calm { 2 } else { 1 };
        let end = steps[..3].iter().sum::<u64>() * scale;
        frame.frame_index = 1;
        frame.next_frame_in_ms = Some(end - request.elapsed_ms);
    }
    Some(frame)
}

pub(super) fn resident_label(request: Request, work: Option<TaskStatus>) -> String {
    if let Some(status) = work {
        return format!("Eva · {} · {}", request.skin.name(), work_label(status));
    }
    let description = match request.pose {
        Pose::LookAt => "专注观察",
        Pose::CelebrateBriefly => "短暂欢呼",
        Pose::GuardFailure => "安静守候",
        _ => {
            return format!(
                "Eva · {} · {} · {}",
                request.skin.name(),
                request.pose.label(),
                request.mood.key()
            )
        }
    };
    format!("Eva · {} · {description}", request.skin.name())
}

pub(super) fn work_badge(request: Request, status: TaskStatus, frame: &mut Frame) -> &'static str {
    let animated = request.motion == Motion::Full && !request.reduced_motion;
    match status {
        TaskStatus::Running if animated => {
            // The heartbeat conveys no progress or time estimate.
            let step = if request.skin == crate::atlas::Skin::Night {
                2400
            } else {
                1200
            };
            let index = (request.elapsed_ms / step % 3) as usize;
            frame.frame_index = index;
            frame.next_frame_in_ms = Some(step - request.elapsed_ms % step);
            ["[RUN .  ]", "[RUN .. ]", "[RUN ...]"][index]
        }
        TaskStatus::Running => "[RUN >]",
        TaskStatus::NeedsReview => "[REVIEW?]",
        TaskStatus::Failed => "[FAIL !]",
        TaskStatus::Succeeded => "[OK +]",
        TaskStatus::Unknown => unreachable!("unknown status has no task pose"),
    }
}
