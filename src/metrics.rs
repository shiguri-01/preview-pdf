use std::time::Duration;

#[cfg(any(test, feature = "dev-tools"))]
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(any(test, feature = "dev-tools"), derive(Serialize))]
#[cfg_attr(any(test, feature = "dev-tools"), serde(rename_all = "snake_case"))]
pub enum RedrawReason {
    Input,
    #[cfg(any(test, feature = "dev-tools"))]
    Command,
    AppEvent,
    RenderComplete,
    PendingWork,
    Timer,
    InputError,
    StateChanged,
}

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct RedrawReasonCounts {
    pub input: u64,
    pub command: u64,
    pub app_event: u64,
    pub render_complete: u64,
    pub pending_work: u64,
    pub timer: u64,
    pub input_error: u64,
    pub state_changed: u64,
}

#[cfg(any(test, feature = "dev-tools"))]
impl RedrawReasonCounts {
    fn record(&mut self, reason: RedrawReason) {
        match reason {
            RedrawReason::Input => self.input += 1,
            RedrawReason::Command => self.command += 1,
            RedrawReason::AppEvent => self.app_event += 1,
            RedrawReason::RenderComplete => self.render_complete += 1,
            RedrawReason::PendingWork => self.pending_work += 1,
            RedrawReason::Timer => self.timer += 1,
            RedrawReason::InputError => self.input_error += 1,
            RedrawReason::StateChanged => self.state_changed += 1,
        }
    }

    fn merge_from(&mut self, other: &Self) {
        self.input += other.input;
        self.command += other.command;
        self.app_event += other.app_event;
        self.render_complete += other.render_complete;
        self.pending_work += other.pending_work;
        self.timer += other.timer;
        self.input_error += other.input_error;
        self.state_changed += other.state_changed;
    }
}

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PerfStats {
    pub cache_hit_rate_l1: f64,
    pub cache_hit_rate_l2: f64,
    pub render_canceled_tasks: usize,
    pub encode_canceled_tasks: usize,
    pub redraw_requests_total: u64,
    pub redraw_by_reason: RedrawReasonCounts,
    collect_samples: bool,
    pub(crate) render_samples_ms: Vec<f64>,
    pub(crate) encode_samples_ms: Vec<f64>,
    pub(crate) blit_samples_ms: Vec<f64>,
    pub(crate) render_queue_wait_samples_ms: Vec<f64>,
    pub(crate) encode_queue_wait_samples_ms: Vec<f64>,
    pub(crate) render_queue_depth_samples: Vec<usize>,
    pub(crate) render_in_flight_samples: Vec<usize>,
    pub(crate) encode_queue_depth_samples: Vec<usize>,
    pub(crate) encode_in_flight_samples: Vec<usize>,
}

#[cfg(not(any(test, feature = "dev-tools")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PerfStats {}

#[cfg(any(test, feature = "dev-tools"))]
impl PerfStats {
    pub fn enable_sample_collection(&mut self) {
        self.collect_samples = true;
    }

    pub fn record_render(&mut self, elapsed: Duration) {
        if self.collect_samples {
            self.render_samples_ms.push(elapsed.as_secs_f64() * 1000.0);
        }
    }

    pub fn record_convert(&mut self, elapsed: Duration) {
        if self.collect_samples {
            self.encode_samples_ms.push(elapsed.as_secs_f64() * 1000.0);
        }
    }

    pub fn record_blit(&mut self, elapsed: Duration) {
        if self.collect_samples {
            self.blit_samples_ms.push(elapsed.as_secs_f64() * 1000.0);
        }
    }

    pub fn record_render_queue_wait(&mut self, elapsed: Duration) {
        if self.collect_samples {
            self.render_queue_wait_samples_ms
                .push(elapsed.as_secs_f64() * 1000.0);
        }
    }

    pub fn record_encode_queue_wait(&mut self, elapsed: Duration) {
        if self.collect_samples {
            self.encode_queue_wait_samples_ms
                .push(elapsed.as_secs_f64() * 1000.0);
        }
    }

    pub fn set_l1_hit_rate(&mut self, rate: f64) {
        self.cache_hit_rate_l1 = rate.clamp(0.0, 1.0);
    }

    pub fn set_l2_hit_rate(&mut self, rate: f64) {
        self.cache_hit_rate_l2 = rate.clamp(0.0, 1.0);
    }

    pub fn set_queue_depth(&mut self, depth: usize) {
        if self.collect_samples {
            self.render_queue_depth_samples.push(depth);
        }
    }

    pub fn set_render_in_flight(&mut self, inflight: usize) {
        if self.collect_samples {
            self.render_in_flight_samples.push(inflight);
        }
    }

    pub fn set_encode_queue_depth(&mut self, depth: usize) {
        if self.collect_samples {
            self.encode_queue_depth_samples.push(depth);
        }
    }

    pub fn set_encode_in_flight(&mut self, inflight: usize) {
        if self.collect_samples {
            self.encode_in_flight_samples.push(inflight);
        }
    }

    pub fn add_render_canceled(&mut self, canceled: usize) {
        self.render_canceled_tasks += canceled;
    }

    pub fn add_encode_canceled(&mut self, canceled: usize) {
        self.encode_canceled_tasks += canceled;
    }

    pub fn record_redraw(&mut self, reason: RedrawReason) {
        self.redraw_requests_total += 1;
        self.redraw_by_reason.record(reason);
    }

    pub(crate) fn merge_from(&mut self, other: &Self) {
        self.cache_hit_rate_l1 += other.cache_hit_rate_l1;
        self.cache_hit_rate_l2 += other.cache_hit_rate_l2;
        self.render_canceled_tasks += other.render_canceled_tasks;
        self.encode_canceled_tasks += other.encode_canceled_tasks;
        self.redraw_requests_total += other.redraw_requests_total;
        self.redraw_by_reason.merge_from(&other.redraw_by_reason);
        self.render_samples_ms
            .extend_from_slice(&other.render_samples_ms);
        self.encode_samples_ms
            .extend_from_slice(&other.encode_samples_ms);
        self.blit_samples_ms
            .extend_from_slice(&other.blit_samples_ms);
        self.render_queue_wait_samples_ms
            .extend_from_slice(&other.render_queue_wait_samples_ms);
        self.encode_queue_wait_samples_ms
            .extend_from_slice(&other.encode_queue_wait_samples_ms);
        self.render_queue_depth_samples
            .extend_from_slice(&other.render_queue_depth_samples);
        self.render_in_flight_samples
            .extend_from_slice(&other.render_in_flight_samples);
        self.encode_queue_depth_samples
            .extend_from_slice(&other.encode_queue_depth_samples);
        self.encode_in_flight_samples
            .extend_from_slice(&other.encode_in_flight_samples);
    }
}

#[cfg(not(any(test, feature = "dev-tools")))]
impl PerfStats {
    #[inline]
    pub fn enable_sample_collection(&mut self) {}
    #[inline]
    pub fn record_render(&mut self, _elapsed: Duration) {}
    #[inline]
    pub fn record_convert(&mut self, _elapsed: Duration) {}
    #[inline]
    pub fn record_blit(&mut self, _elapsed: Duration) {}
    #[inline]
    pub fn record_render_queue_wait(&mut self, _elapsed: Duration) {}
    #[inline]
    pub fn record_encode_queue_wait(&mut self, _elapsed: Duration) {}
    #[inline]
    pub fn set_l1_hit_rate(&mut self, _rate: f64) {}
    #[inline]
    pub fn set_l2_hit_rate(&mut self, _rate: f64) {}
    #[inline]
    pub fn set_queue_depth(&mut self, _depth: usize) {}
    #[inline]
    pub fn set_render_in_flight(&mut self, _inflight: usize) {}
    #[inline]
    pub fn set_encode_queue_depth(&mut self, _depth: usize) {}
    #[inline]
    pub fn set_encode_in_flight(&mut self, _inflight: usize) {}
    #[inline]
    pub fn add_render_canceled(&mut self, _canceled: usize) {}
    #[inline]
    pub fn add_encode_canceled(&mut self, _canceled: usize) {}
    #[inline]
    pub fn record_redraw(&mut self, _reason: RedrawReason) {}
}
