//! El control de congestión del video: BBR y Cubic a la par, y manda el que deje más.
//!
//! - BBR no se frena con la pérdida suelta de un Wi-Fi malo, pero mide la red con lo que
//!   se manda: con la pantalla quieta cree que la red es lenta y, al moverse algo, entrega
//!   el video a cuentagotas (medido: de 8 Mb/s a 0,3 por una red de 40).
//! - Cubic guarda su ventana mientras no hay qué mandar, pero la pérdida lo frena.
//!
//! Que entre los dos no llenen la cola lo cuida `RateControl` (`video.rs`), que baja el
//! bitrate apenas los cuadros se demoran.

use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

use noq_proto::congestion::{Bbr3Config, Controller, ControllerFactory, ControllerMetrics, CubicConfig};
use noq_proto::RttEstimator;

#[derive(Debug, Default)]
pub(crate) struct VideoCongestionConfig;

impl ControllerFactory for VideoCongestionConfig {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Box::new(VideoCongestion {
            bbr: Arc::new(Bbr3Config::default()).build(now, current_mtu),
            cubic: Arc::new(CubicConfig::default()).build(now, current_mtu),
            rtt: None,
        })
    }
}

#[derive(Debug)]
struct VideoCongestion {
    bbr: Box<dyn Controller>,
    cubic: Box<dyn Controller>,
    rtt: Option<Duration>,
}

impl Controller for VideoCongestion {
    fn on_sent(&mut self, now: Instant, bytes: u64, largest_pn: u64) {
        self.bbr.on_sent(now, bytes, largest_pn);
        self.cubic.on_sent(now, bytes, largest_pn);
    }

    fn on_packet_sent(&mut self, now: Instant, bytes: u16, pn: u64) {
        self.bbr.on_packet_sent(now, bytes, pn);
        self.cubic.on_packet_sent(now, bytes, pn);
    }

    fn on_cwnd_limited(&mut self) {
        self.bbr.on_cwnd_limited();
        self.cubic.on_cwnd_limited();
    }

    fn on_ack(&mut self, now: Instant, sent: Instant, bytes: u64, pn: u64, app_limited: bool, rtt: &RttEstimator) {
        self.rtt = Some(rtt.get());
        self.bbr.on_ack(now, sent, bytes, pn, app_limited, rtt);
        self.cubic.on_ack(now, sent, bytes, pn, app_limited, rtt);
    }

    fn on_end_acks(&mut self, now: Instant, in_flight: u64, app_limited: bool, largest_packet_num_acked: Option<u64>) {
        self.bbr.on_end_acks(now, in_flight, app_limited, largest_packet_num_acked);
        self.cubic.on_end_acks(now, in_flight, app_limited, largest_packet_num_acked);
    }

    fn on_congestion_event(&mut self, now: Instant, sent: Instant, is_persistent_congestion: bool, is_ecn: bool, lost_bytes: u64, largest_lost_pn: u64) {
        self.bbr.on_congestion_event(now, sent, is_persistent_congestion, is_ecn, lost_bytes, largest_lost_pn);
        self.cubic.on_congestion_event(now, sent, is_persistent_congestion, is_ecn, lost_bytes, largest_lost_pn);
    }

    fn on_packet_lost(&mut self, lost_bytes: u16, pn: u64, now: Instant) {
        self.bbr.on_packet_lost(lost_bytes, pn, now);
        self.cubic.on_packet_lost(lost_bytes, pn, now);
    }

    fn on_spurious_congestion_event(&mut self) {
        self.bbr.on_spurious_congestion_event();
        self.cubic.on_spurious_congestion_event();
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.bbr.on_mtu_update(new_mtu);
        self.cubic.on_mtu_update(new_mtu);
    }

    fn on_ack_frequency_update(&mut self, ack_eliciting_threshold: u64, requested_max_ack_delay: Duration) {
        self.bbr.on_ack_frequency_update(ack_eliciting_threshold, requested_max_ack_delay);
        self.cubic.on_ack_frequency_update(ack_eliciting_threshold, requested_max_ack_delay);
    }

    fn window(&self) -> u64 {
        self.bbr.window().max(self.cubic.window())
    }

    fn metrics(&self) -> ControllerMetrics {
        let mut metrics = self.bbr.metrics();
        metrics.congestion_window = self.window();
        // Cubic no dice su ritmo: su ventana en un RTT, con el margen de QUIC (RFC 9002, 7.7).
        if let Some(rtt) = self.rtt.filter(|rtt| !rtt.is_zero()) {
            let cubic = (self.cubic.window() as f64 * 1.25 / rtt.as_secs_f64()) as u64;
            metrics.pacing_rate = metrics.pacing_rate.map(|bbr| bbr.max(cubic));
        }
        metrics
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self { bbr: self.bbr.clone_box(), cubic: self.cubic.clone_box(), rtt: self.rtt })
    }

    fn initial_window(&self) -> u64 {
        self.bbr.initial_window().max(self.cubic.initial_window())
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}
