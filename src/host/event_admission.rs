//! 在执行前为最终 Host backing store 预留，完成交付不再次竞争额度。 / Reserves final Host backing stores before execution so completion delivery needs no further admission.

use std::{fmt, sync::Arc};

use tiangz_transport::buffer_budget::{BufferBudget, BufferBudgetSnapshot, BufferReservation};

use crate::process::{
    ProcessIngressTrySendError,
    control_ingress::{ControlAdmission, ControlAdmissionSnapshot, ControlReservation},
};

pub(crate) const EVENT_OVERHEAD: usize = 128;
const DATA_CAPACITY: usize = 512 * 1024 * 1024;

pub(crate) struct EventAdmission {
    data: Arc<BufferBudget>,
    disconnects: Arc<ControlAdmission>,
}

/// 仅代表数据事件载荷的字节预留，类型上与断线控制预留隔离，确保缩减只发生在数据回复上。
/// Represents a byte reservation exclusively for data event payloads, separated at the type level from disconnect reservations so shrinking applies only to data replies.
pub(crate) struct DataEventReservation {
    held: BufferReservation,
    bytes: usize,
}

impl fmt::Debug for DataEventReservation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("EventBytes").field(&self.bytes).finish()
    }
}

pub(crate) enum EventReservation {
    Data(DataEventReservation),
    Disconnect { _held: ControlReservation },
}

impl From<DataEventReservation> for EventReservation {
    fn from(value: DataEventReservation) -> Self {
        Self::Data(value)
    }
}

impl fmt::Debug for EventReservation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Data(data) => fmt::Debug::fmt(data, f),
            Self::Disconnect { .. } => f.write_str("DisconnectBytes"),
        }
    }
}

impl EventAdmission {
    pub(crate) fn new() -> Arc<Self> {
        Self::with_capacity(DATA_CAPACITY)
    }

    pub(crate) fn with_capacity(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            data: BufferBudget::new(capacity),
            disconnects: ControlAdmission::new(),
        })
    }

    /// 只拒绝尚未执行的新工作；回复使用发起调用前已取得的守卫。 / Rejects only new unexecuted work; replies use the guard obtained before dispatch.
    pub(crate) fn try_reserve(&self, payload: usize) -> Option<DataEventReservation> {
        let bytes = payload.checked_add(EVENT_OVERHEAD)?;
        Some(DataEventReservation {
            held: self.data.try_reserve(bytes)?,
            bytes,
        })
    }

    pub(crate) fn try_disconnect(&self) -> Result<EventReservation, ProcessIngressTrySendError> {
        Ok(EventReservation::Disconnect {
            _held: self.disconnects.try_reserve()?,
        })
    }

    /// 沿用原连接清理任务与期限，不为容量不足增设后台队列。 / Uses the original connection cleanup task and deadline without spawning a capacity wait queue.
    pub(crate) async fn reserve_disconnect(
        &self,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<EventReservation, String> {
        Ok(EventReservation::Disconnect {
            _held: self.disconnects.reserve_disconnect(deadline).await?,
        })
    }

    pub(crate) fn close(&self) {
        self.disconnects.close();
    }

    pub(crate) fn snapshot(&self) -> BufferBudgetSnapshot {
        self.data.snapshot()
    }

    pub(crate) fn disconnect_snapshot(&self) -> ControlAdmissionSnapshot {
        self.disconnects.snapshot()
    }
}

impl DataEventReservation {
    /// 确认实际回复后只缩减；不得在业务已执行后尝试追加额度，异常超限时保留原预留并记录日志，不触发进程 panic。
    /// Only shrinks after the actual reply is known; never acquires extra capacity after execution, keeping the original reservation and logging instead of panicking on unexpected excess.
    pub(crate) fn shrink(&mut self, payload: usize) -> bool {
        let Some(cost) = payload.checked_add(EVENT_OVERHEAD) else {
            tracing::error!(
                target: "tiangz::host",
                payload,
                reserved_bytes = self.bytes,
                "host event reply length overflowed while shrinking reservation"
            );
            return false;
        };
        if cost > self.bytes {
            tracing::error!(
                target: "tiangz::host",
                payload,
                cost,
                reserved_bytes = self.bytes,
                "host event reply exceeded its pre-execution reservation; keeping existing budget"
            );
            return false;
        }
        if !self.held.try_resize(cost) {
            tracing::error!(
                target: "tiangz::host",
                cost,
                reserved_bytes = self.bytes,
                "shrinking host event reservation unexpectedly failed"
            );
            return false;
        }
        self.bytes = cost;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn disconnect_capacity_preserves_deadline_cancel_and_receiver_close() {
        let admission = EventAdmission::with_capacity(EVENT_OVERHEAD);
        let data = admission.try_reserve(0).unwrap();
        let mut held = (0..65_536)
            .map(|_| admission.try_disconnect().unwrap())
            .collect::<Vec<_>>();
        assert!(matches!(
            admission.try_disconnect(),
            Err(ProcessIngressTrySendError::Overloaded)
        ));
        let mut wait = Box::pin(admission.reserve_disconnect(None));
        assert!(futures_util::poll!(&mut wait).is_pending());
        drop(wait);
        assert!(
            admission
                .reserve_disconnect(Some(tokio::time::Instant::now()))
                .await
                .unwrap_err()
                .contains("deadline")
        );
        let mut wait = Box::pin(admission.reserve_disconnect(None));
        assert!(futures_util::poll!(&mut wait).is_pending());
        held.pop();
        let recovered = wait.await.unwrap();
        assert_eq!(admission.disconnect_snapshot().reserved, 65_536);
        let mut wait = Box::pin(admission.reserve_disconnect(None));
        assert!(futures_util::poll!(&mut wait).is_pending());
        admission.close();
        assert!(wait.await.unwrap_err().contains("stopped"));
        drop(held);
        drop(recovered);
        assert_eq!(admission.disconnect_snapshot().reserved, 0);
        assert_eq!(admission.snapshot().used_bytes, EVENT_OVERHEAD as u64);
        drop(data);
        assert_eq!(admission.snapshot().used_bytes, 0);
    }

    #[test]
    fn r_p1_4_data_reservation_shrink_preserves_budget_and_max_scene_frame_len_matches_transport() {
        assert_eq!(
            crate::host::MAX_SCENE_FRAME_LEN,
            crate::transport::MAX_SCENE_FRAME_LEN
        );
        assert_eq!(crate::host::MAX_SCENE_FRAME_LEN, 1024 * 1024);
        let admission = EventAdmission::with_capacity(1024);
        let mut reservation = admission.try_reserve(256).unwrap();
        let initial = (256 + EVENT_OVERHEAD) as u64;
        assert_eq!(admission.snapshot().used_bytes, initial);

        assert!(!reservation.shrink(512));
        assert_eq!(admission.snapshot().used_bytes, initial);

        assert!(!reservation.shrink(usize::MAX));
        assert_eq!(admission.snapshot().used_bytes, initial);

        assert!(reservation.shrink(64));
        assert_eq!(
            admission.snapshot().used_bytes,
            (64 + EVENT_OVERHEAD) as u64
        );

        drop(reservation);
        assert_eq!(admission.snapshot().used_bytes, 0);
    }
}
