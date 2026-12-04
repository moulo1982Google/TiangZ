//! 使用 Rust 独占缓冲区和显式参数配置包装固定版本的 C KCP 实现。 / Wraps the pinned C KCP implementation with owned Rust buffers and explicit profiles.

#[cfg(test)]
mod buffer_tests;
mod buffers;

use crate::buffer_budget::BufferBudget;
use buffers::{CacheReservation, OutputQueue, SESSION_BUFFER_LIMIT};
use std::ffi::{c_char, c_int, c_long, c_void};
use std::ptr::NonNull;
use std::sync::Arc;

use anyhow::{Result, bail};
use bytes::Bytes;

#[repr(C)]
struct IKcpcb {
    _private: [u8; 0],
}

type OutputCallback = unsafe extern "C" fn(
    buffer: *const c_char,
    length: c_int,
    kcp: *mut IKcpcb,
    user: *mut c_void,
) -> c_int;

#[allow(unsafe_code)]
unsafe extern "C" {
    fn ikcp_create(conv: u32, user: *mut c_void) -> *mut IKcpcb;
    fn ikcp_release(kcp: *mut IKcpcb);
    fn ikcp_setoutput(kcp: *mut IKcpcb, output: Option<OutputCallback>);
    fn ikcp_recv(kcp: *mut IKcpcb, buffer: *mut c_char, length: c_int) -> c_int;
    fn ikcp_send(kcp: *mut IKcpcb, buffer: *const c_char, length: c_int) -> c_int;
    fn ikcp_update(kcp: *mut IKcpcb, current: u32);
    fn ikcp_check(kcp: *const IKcpcb, current: u32) -> u32;
    fn ikcp_input(kcp: *mut IKcpcb, data: *const c_char, size: c_long) -> c_int;
    fn ikcp_peeksize(kcp: *const IKcpcb) -> c_int;
    fn ikcp_setmtu(kcp: *mut IKcpcb, mtu: c_int) -> c_int;
    fn ikcp_wndsize(kcp: *mut IKcpcb, send_window: c_int, receive_window: c_int) -> c_int;
    fn ikcp_nodelay(
        kcp: *mut IKcpcb,
        nodelay: c_int,
        interval: c_int,
        resend: c_int,
        disable_congestion_control: c_int,
    ) -> c_int;
    fn ets_kcp_set_min_rto(kcp: *mut IKcpcb, min_rto: u32);
    fn ets_kcp_initial_buffer_bound(mtu: u32) -> u64;
    fn ets_kcp_buffer_bound(kcp: *const IKcpcb) -> u64;
    fn ets_kcp_send_buffer_bound(kcp: *const IKcpcb, length: u32) -> u64;
    fn ets_kcp_input_buffer_bound(kcp: *const IKcpcb, pushes: u32) -> u64;
    #[cfg(test)]
    fn ets_kcp_get_min_rto(kcp: *const IKcpcb) -> u32;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KcpProfile {
    Inner,
    Outer,
}

#[derive(Clone, Copy, Debug)]
pub struct KcpConfig {
    pub(crate) mtu: u16,
    pub(crate) send_window: u16,
    pub(crate) receive_window: u16,
    pub(crate) nodelay: bool,
    pub(crate) interval_ms: u16,
    pub(crate) fast_resend: u16,
    pub(crate) disable_congestion_control: bool,
    pub(crate) min_rto_ms: u16,
}

impl KcpConfig {
    pub fn for_profile(profile: KcpProfile) -> Self {
        let (mtu, send_window, receive_window) = match profile {
            KcpProfile::Inner => (1400, 1024, 1024),
            KcpProfile::Outer => (470, 256, 256),
        };
        Self {
            mtu,
            send_window,
            receive_window,
            nodelay: true,
            interval_ms: 10,
            fast_resend: 2,
            disable_congestion_control: true,
            min_rto_ms: 30,
        }
    }
}

pub struct KcpSession {
    kcp: NonNull<IKcpcb>,
    output: NonNull<OutputQueue>,
    cache: CacheReservation,
    mss: usize,
}

// SAFETY: KCP 状态由 KcpSession 独占，且 C 回调 kcp_output 仅在持有 &mut self 的同步调用期间访问 self.output；
// 在线程间移动 KcpSession 是安全的，但不可并发共享（未实现 Sync）。
// SAFETY: KCP state is exclusively owned by KcpSession and the C callback kcp_output only accesses self.output
// synchronously during &mut self calls; moving a session across threads is safe, while concurrent sharing is not (!Sync).
#[allow(unsafe_code)]
unsafe impl Send for KcpSession {}

#[allow(unsafe_code)]
impl KcpSession {
    pub fn new(conv: u32, config: KcpConfig) -> Result<Self> {
        Self::new_with_budget(conv, config, BufferBudget::new(SESSION_BUFFER_LIMIT))
    }

    /// 会话仍受独立 4 MiB 限额，并共享调用方的进程额度。 / Retains a 4 MiB per-session limit while sharing the caller's process budget.
    pub fn new_with_budget(
        conv: u32,
        config: KcpConfig,
        process: Arc<BufferBudget>,
    ) -> Result<Self> {
        Self::new_with_limits(conv, config, process, SESSION_BUFFER_LIMIT)
    }

    fn new_with_limits(
        conv: u32,
        config: KcpConfig,
        process: Arc<BufferBudget>,
        session_limit: usize,
    ) -> Result<Self> {
        validate_config(config)?;
        // SAFETY: 纯计算函数，不解引用指针，按固定 MTU 返回 C KCP 初始缓存上界。
        // SAFETY: Pure calculation with no pointer dereference returning the pinned C KCP initial buffer bound for the MTU.
        let initial =
            usize::try_from(unsafe { ets_kcp_initial_buffer_bound(u32::from(config.mtu)) })?;
        let output_box = Box::new(OutputQueue::new(process, session_limit));
        let cache = CacheReservation::new(&output_box.session, &output_box.process, initial)?;
        let output_raw = Box::into_raw(output_box);
        // SAFETY: Box::into_raw 对已分配堆对象永不返回空指针，且转为裸指针后解除 Box 的 noalias 独占别名标记。
        // SAFETY: Box::into_raw never returns null for a heap allocation and relinquishes Box's unique noalias provenance.
        let output = unsafe { NonNull::new_unchecked(output_raw) };
        // SAFETY: output.as_ptr() 指向稳定堆地址，且在 ikcp_release 之后才于 Drop 中回收。
        // SAFETY: output.as_ptr() points to a stable heap address reclaimed only in Drop after ikcp_release.
        let Some(kcp) =
            NonNull::new(unsafe { ikcp_create(conv, output.as_ptr().cast::<c_void>()) })
        else {
            // SAFETY: ikcp_create 返回空未保留该指针，此处作为唯一所有者立即回收避免泄漏。
            // SAFETY: ikcp_create returned null without retaining the pointer; reclaim it immediately as sole owner to avoid leaking.
            unsafe {
                drop(Box::from_raw(output.as_ptr()));
            }
            bail!("ikcp_create failed");
        };

        let mut session = Self {
            kcp,
            output,
            cache,
            mss: usize::from(config.mtu) - 24,
        };
        // SAFETY: session.kcp 由 ikcp_create 有效创建且由 session 独占。
        // SAFETY: session.kcp is a valid, exclusively owned handle created by ikcp_create.
        unsafe {
            ikcp_setoutput(session.kcp.as_ptr(), Some(kcp_output));
        }
        session.apply_config(config)?;
        session.reconcile_cache()?;
        Ok(session)
    }

    fn output(&self) -> &OutputQueue {
        // SAFETY: self.output 在 KcpSession 生命周期内始终有效，且无 C 回调在当前 Rust 借用期间运行。
        // SAFETY: self.output remains valid for the lifetime of KcpSession and no C callback executes during this Rust borrow.
        unsafe { self.output.as_ref() }
    }

    fn output_mut(&mut self) -> &mut OutputQueue {
        // SAFETY: &mut self 保证对 self.output 的独占访问，且该可变借用不会跨越任何可能触发 kcp_output 的 C 调用。
        // SAFETY: &mut self guarantees exclusive access to self.output and this mutable borrow never spans any C call that can invoke kcp_output.
        unsafe { self.output.as_mut() }
    }

    pub fn send(&mut self, payload: &[u8]) -> Result<()> {
        self.output().check()?;
        let length = c_int::try_from(payload.len())?;
        // SAFETY: self.kcp 有效且本调用只读取 C 状态计算发送后的缓冲上界。
        // SAFETY: self.kcp is valid and this call only reads C state to compute the post-send buffer bound.
        let bound = unsafe { ets_kcp_send_buffer_bound(self.kcp.as_ptr(), length as u32) };
        if bound == 0 {
            bail!("KCP message exceeds the pinned implementation's fragment limit");
        }
        self.cache.resize(usize::try_from(bound)?)?;
        // SAFETY: self.kcp 有效，payload 切片在调用期间可读且长度为 length，且此时未持有任何 OutputQueue 引用。
        // SAFETY: self.kcp is valid, payload is readable for length bytes during the call, and no OutputQueue reference is live.
        let result =
            unsafe { ikcp_send(self.kcp.as_ptr(), payload.as_ptr().cast::<c_char>(), length) };
        self.reconcile_cache()?;
        if result < 0 {
            bail!("ikcp_send failed with code {result}");
        }
        Ok(())
    }

    pub fn input(&mut self, datagram: &[u8]) -> Result<()> {
        self.output().check()?;
        let length = c_long::try_from(datagram.len())?;
        let pushes = input_push_count(datagram, self.mss)?;
        // SAFETY: self.kcp 有效且本调用仅读取 C 状态估算接收缓冲上界。
        // SAFETY: self.kcp is valid and this call only reads C state to estimate the receive buffer bound.
        let bound = unsafe { ets_kcp_input_buffer_bound(self.kcp.as_ptr(), pushes) };
        self.cache.resize(usize::try_from(bound)?)?;
        // SAFETY: self.kcp 有效，datagram 在调用期间有效且长度为 length，且未持有任何 OutputQueue 引用。
        // SAFETY: self.kcp is valid, datagram is valid for length bytes during the call, and no OutputQueue reference is live.
        let result = unsafe {
            ikcp_input(
                self.kcp.as_ptr(),
                datagram.as_ptr().cast::<c_char>(),
                length,
            )
        };
        self.reconcile_cache()?;
        if result < 0 {
            bail!("ikcp_input rejected datagram with code {result}");
        }
        Ok(())
    }

    /// 输出回调拒绝须显式终结 Session，不允许静默丢掉可靠报文。 / Output callback rejection terminates the session explicitly instead of silently losing reliable data.
    pub fn update(&mut self, now_ms: u32) -> Result<()> {
        self.output().check()?;
        // SAFETY: self.kcp 有效且此时无任何 Rust 对 OutputQueue 的借用存活，C 同步回调 kcp_output 可安全独占访问 user。
        // SAFETY: self.kcp is valid and no Rust borrow of OutputQueue is live, so C's synchronous kcp_output callback has exclusive access to user.
        unsafe { ikcp_update(self.kcp.as_ptr(), now_ms) };
        self.output().check()
    }

    pub fn next_update_ms(&self, now_ms: u32) -> u32 {
        // SAFETY: self.kcp 有效且 ikcp_check 仅只读检查下一次刷新时刻，不触发回调。
        // SAFETY: self.kcp is valid and ikcp_check performs a read-only check without invoking callbacks.
        unsafe { ikcp_check(self.kcp.as_ptr(), now_ms) }
    }

    pub fn receive(&mut self) -> Result<Option<Vec<u8>>> {
        self.output().check()?;
        // SAFETY: self.kcp 有效且 ikcp_peeksize 只读取队首可读消息长度。
        // SAFETY: self.kcp is valid and ikcp_peeksize only inspects the next readable message length.
        let length = unsafe { ikcp_peeksize(self.kcp.as_ptr()) };
        if length < 0 {
            return Ok(None);
        }
        let mut payload = vec![0_u8; usize::try_from(length)?];
        // SAFETY: self.kcp 有效，payload 缓冲区至少有 length 字节可写，且未持有 OutputQueue 引用。
        // SAFETY: self.kcp is valid, payload has at least length writable bytes, and no OutputQueue reference is live.
        let received = unsafe {
            ikcp_recv(
                self.kcp.as_ptr(),
                payload.as_mut_ptr().cast::<c_char>(),
                length,
            )
        };
        self.reconcile_cache()?;
        if received < 0 {
            bail!("ikcp_recv failed with code {received}");
        }
        payload.truncate(usize::try_from(received)?);
        Ok(Some(payload))
    }

    /// 返回的字节（含克隆/切片）保留额度至最后引用释放。 / Returned bytes, clones and slices retain their quota until the final reference drops.
    pub fn take_output(&mut self) -> Option<Bytes> {
        self.output_mut().datagrams.pop_front()
    }

    fn reconcile_cache(&mut self) -> Result<()> {
        // SAFETY: self.kcp 有效且本调用只读取 C 当前缓冲占用上界。
        // SAFETY: self.kcp is valid and this call only reads C's current buffer bound.
        let bound = unsafe { ets_kcp_buffer_bound(self.kcp.as_ptr()) };
        let result = usize::try_from(bound)
            .map_err(|_| anyhow::anyhow!("KCP cache bound overflowed usize: {bound}"))
            .and_then(|bytes| self.cache.shrink_to(bytes));
        if let Err(error) = &result {
            let output = self.output_mut();
            if output.failure.is_none() {
                output.failure = Some(error.to_string());
            }
        }
        result
    }

    fn apply_config(&mut self, config: KcpConfig) -> Result<()> {
        // SAFETY: self.kcp 有效且由 &mut self 独占，配置参数已由 validate_config 校验。
        // SAFETY: self.kcp is valid and exclusively owned via &mut self; parameters were checked by validate_config.
        let mtu_result = unsafe { ikcp_setmtu(self.kcp.as_ptr(), c_int::from(config.mtu)) };
        if mtu_result < 0 {
            bail!("ikcp_setmtu failed with code {mtu_result}");
        }
        // SAFETY: self.kcp 有效且窗口大小非零，无 OutputQueue 引用存活。
        // SAFETY: self.kcp is valid with non-zero windows and no OutputQueue reference is live.
        let window_result = unsafe {
            ikcp_wndsize(
                self.kcp.as_ptr(),
                c_int::from(config.send_window),
                c_int::from(config.receive_window),
            )
        };
        if window_result < 0 {
            bail!("ikcp_wndsize failed with code {window_result}");
        }
        // SAFETY: self.kcp 有效且 nodelay 参数在合法范围内。
        // SAFETY: self.kcp is valid and nodelay parameters are within valid ranges.
        let nodelay_result = unsafe {
            ikcp_nodelay(
                self.kcp.as_ptr(),
                c_int::from(config.nodelay),
                c_int::from(config.interval_ms),
                c_int::from(config.fast_resend),
                c_int::from(config.disable_congestion_control),
            )
        };
        if nodelay_result < 0 {
            bail!("ikcp_nodelay failed with code {nodelay_result}");
        }
        // SAFETY: self.kcp 有效且 min_rto_ms 非零。
        // SAFETY: self.kcp is valid and min_rto_ms is non-zero.
        unsafe {
            ets_kcp_set_min_rto(self.kcp.as_ptr(), u32::from(config.min_rto_ms));
        }
        Ok(())
    }

    #[cfg(test)]
    fn min_rto_ms(&self) -> u32 {
        // SAFETY: self.kcp 有效且仅读取 rx_minrto 字段。
        // SAFETY: self.kcp is valid and only reads the rx_minrto field.
        unsafe { ets_kcp_get_min_rto(self.kcp.as_ptr()) }
    }
}

#[allow(unsafe_code)]
impl Drop for KcpSession {
    fn drop(&mut self) {
        // 先释放 C 侧句柄再释放 OutputQueue，确保 C 侧不会保留悬垂 user 指针。
        // Release the C handle before freeing OutputQueue so C never retains a dangling user pointer.
        // SAFETY: self.kcp 由 ikcp_create 创建并独占，仅在此处释放一次。
        // SAFETY: self.kcp was exclusively created by ikcp_create and is released once here.
        unsafe { ikcp_release(self.kcp.as_ptr()) };
        // SAFETY: self.output 来自 Box::into_raw，此时 C 句柄已销毁且无任何 Rust 借用存活，独占回收。
        // SAFETY: self.output came from Box::into_raw; the C handle is now destroyed and no Rust borrows remain, so reclamation is exclusive.
        unsafe {
            drop(Box::from_raw(self.output.as_ptr()));
        }
    }
}

fn validate_config(config: KcpConfig) -> Result<()> {
    if !(50..=1500).contains(&config.mtu) {
        bail!("KCP MTU must be between 50 and 1500");
    }
    if config.send_window == 0 || config.receive_window == 0 {
        bail!("KCP send and receive windows must not be zero");
    }
    if !(10..=5_000).contains(&config.interval_ms) {
        bail!("KCP interval must be between 10 and 5000 milliseconds");
    }
    if config.min_rto_ms == 0 {
        bail!("KCP min RTO must not be zero");
    }
    Ok(())
}

#[allow(unsafe_code)]
unsafe extern "C" fn kcp_output(
    buffer: *const c_char,
    length: c_int,
    _kcp: *mut IKcpcb,
    user: *mut c_void,
) -> c_int {
    if user.is_null() {
        return -1;
    }
    // SAFETY: user 是 KcpSession::new_with_limits 通过 Box::into_raw 分配的 OutputQueue；
    // 调用发生于持有 &mut self 的同步 ikcp_update/ikcp_flush 期间，此时 Rust 侧无任何对 OutputQueue 的借用存活。
    // SAFETY: user is the OutputQueue allocated via Box::into_raw in KcpSession::new_with_limits;
    // this callback runs synchronously inside ikcp_update/ikcp_flush under &mut self while no Rust borrow of OutputQueue exists.
    let output = unsafe { &mut *user.cast::<OutputQueue>() };
    if buffer.is_null() || length < 0 {
        output.failure = Some("invalid C output buffer".into());
        return -1;
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: 上方已确认 buffer 非空且 length >= 0，ikcp 保证该缓冲区在回调返回前至少可读 length 字节。
        // SAFETY: buffer is verified non-null and length >= 0 above; ikcp guarantees at least length readable bytes for the duration of the callback.
        let bytes = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), length as usize) };
        output.push(bytes)
    }));
    match result {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => {
            if output.failure.is_none() {
                output.failure = Some(error.to_string());
            }
            -1
        }
        Err(_) => {
            output.failure = Some("output callback panicked".into());
            -1
        }
    }
}

// Validate before C allocation: every PUSH segment must fit the configured MSS used by the bound.
fn input_push_count(mut datagram: &[u8], mss: usize) -> Result<u32> {
    if datagram.len() < 24 {
        bail!("KCP datagram is shorter than a segment header");
    }
    let mut pushes = 0_u32;
    while datagram.len() >= 24 {
        let length =
            u32::from_le_bytes([datagram[20], datagram[21], datagram[22], datagram[23]]) as usize;
        if length > datagram.len() - 24 {
            bail!("KCP segment payload is truncated");
        }
        match datagram[4] {
            81 => {
                if length > mss {
                    bail!("KCP segment exceeds configured MSS");
                }
                pushes = pushes
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("too many KCP segments"))?;
            }
            82..=84 => {}
            _ => bail!("invalid KCP segment command"),
        }
        datagram = &datagram[24 + length..];
    }
    Ok(pushes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_kcp_sessions_exchange_message_boundaries() {
        let config = KcpConfig::for_profile(KcpProfile::Outer);
        let mut left = KcpSession::new(42, config).unwrap();
        let mut right = KcpSession::new(42, config).unwrap();
        left.send(b"first").unwrap();
        left.send(&vec![7_u8; 4096]).unwrap();

        let mut received = Vec::new();
        for now_ms in (0..2_000).step_by(10) {
            left.update(now_ms).unwrap();
            right.update(now_ms).unwrap();
            transfer_output(&mut left, &mut right);
            transfer_output(&mut right, &mut left);
            while let Some(message) = right.receive().unwrap() {
                received.push(message);
            }
            if received.len() == 2 {
                break;
            }
        }

        assert_eq!(received[0], b"first");
        assert_eq!(received[1], vec![7_u8; 4096]);
        assert!(left.next_update_ms(2_000) >= 2_000);
    }

    #[test]
    fn official_kcp_retransmits_a_dropped_datagram() {
        let config = KcpConfig::for_profile(KcpProfile::Outer);
        let mut left = KcpSession::new(7, config).unwrap();
        let mut right = KcpSession::new(7, config).unwrap();
        let expected = vec![0x5a_u8; 32 * 1024];
        left.send(&expected).unwrap();
        let mut dropped_first_datagram = false;
        let mut actual = None;

        for now_ms in (0..10_000).step_by(10) {
            left.update(now_ms).unwrap();
            right.update(now_ms).unwrap();
            while let Some(datagram) = left.take_output() {
                if !dropped_first_datagram {
                    dropped_first_datagram = true;
                    continue;
                }
                right.input(&datagram).unwrap();
            }
            transfer_output(&mut right, &mut left);
            if let Some(message) = right.receive().unwrap() {
                actual = Some(message);
                break;
            }
        }

        assert!(dropped_first_datagram);
        assert_eq!(actual.as_deref(), Some(expected.as_slice()));
    }

    #[test]
    fn et_profiles_apply_inner_and_outer_limits() {
        let inner = KcpConfig::for_profile(KcpProfile::Inner);
        assert_eq!(
            (inner.mtu, inner.send_window, inner.receive_window),
            (1400, 1024, 1024)
        );
        let outer = KcpConfig::for_profile(KcpProfile::Outer);
        assert_eq!(
            (outer.mtu, outer.send_window, outer.receive_window),
            (470, 256, 256)
        );
        assert_eq!(outer.min_rto_ms, 30);

        let mut session = KcpSession::new(11, outer).unwrap();
        assert_eq!(session.min_rto_ms(), 30);
        session.send(&vec![1_u8; 4096]).unwrap();
        session.update(0).unwrap();
        while let Some(datagram) = session.take_output() {
            assert!(datagram.len() <= 470);
        }
    }

    fn transfer_output(source: &mut KcpSession, target: &mut KcpSession) {
        while let Some(datagram) = source.take_output() {
            target.input(&datagram).unwrap();
        }
    }
}
