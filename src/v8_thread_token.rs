//! V8 线程所有权登记与同步 op 线程凭证；仅定义于 `tiangz_transport` 库 crate，保证宿主与外置模块共享唯一线程登记表与实例代次。
//! V8 thread ownership registration and synchronous op tokens; defined solely in `tiangz_transport` so the host and external modules share one registry and instance allocator.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;

use deno_core::OpState;
use deno_error::JsErrorBox;

/// V8 isolate 单调非零实例代次标识；同一进程内永不复用。
/// Monotonic non-zero V8 isolate instance generation id, never reused within a process.
pub type V8IsolateInstanceId = u64;

static NEXT_ISOLATE_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_ISOLATES: OnceLock<Mutex<HashMap<V8IsolateInstanceId, ThreadId>>> = OnceLock::new();

thread_local! {
    static CURRENT_ISOLATE_INSTANCE: Cell<Option<V8IsolateInstanceId>> = const { Cell::new(None) };
}

fn active_isolates() -> &'static Mutex<HashMap<V8IsolateInstanceId, ThreadId>> {
    ACTIVE_ISOLATES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn allocate_instance_id() -> Result<V8IsolateInstanceId, V8ThreadTokenError> {
    NEXT_ISOLATE_INSTANCE_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1)
        })
        .map_err(|_| V8ThreadTokenError::InstanceIdExhausted)
}

fn verify_active_instance(
    expected_instance: V8IsolateInstanceId,
) -> Result<(), V8ThreadTokenError> {
    if expected_instance == 0 {
        return Err(V8ThreadTokenError::InvalidInstanceId);
    }
    let current_instance = CURRENT_ISOLATE_INSTANCE.with(Cell::get);
    if current_instance == Some(expected_instance) {
        return Ok(());
    }
    let current_thread = std::thread::current().id();
    let owner_thread = active_isolates()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&expected_instance)
        .copied();
    if let Some(owner_thread) = owner_thread
        && owner_thread != current_thread
    {
        return Err(V8ThreadTokenError::WrongThread {
            expected_instance,
            owner_thread,
            current_thread,
        });
    }
    match current_instance {
        Some(actual) => Err(V8ThreadTokenError::InstanceMismatch {
            expected: expected_instance,
            actual,
        }),
        None => Err(V8ThreadTokenError::NotRegistered),
    }
}

/// V8 线程凭证登记、校验与受控存储访问失败的显式错误类型。
/// Explicit error type for V8 thread token registration, validation, and guarded store access failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum V8ThreadTokenError {
    /// 当前线程未登记任何活动 V8 isolate。 / No active V8 isolate is registered on the current thread.
    NotRegistered,
    /// 当前线程已有未注销的活动 V8 isolate，拒绝覆盖登记。 / Current thread already owns an active V8 isolate.
    AlreadyRegistered {
        active_instance: V8IsolateInstanceId,
    },
    /// 请求的实例代次属于另一线程，禁止跨线程访问。 / Requested isolate instance belongs to a different thread.
    WrongThread {
        expected_instance: V8IsolateInstanceId,
        owner_thread: ThreadId,
        current_thread: ThreadId,
    },
    /// 当前线程活动实例代次与期望不符。 / Active isolate instance on this thread differs from expected.
    InstanceMismatch {
        expected: V8IsolateInstanceId,
        actual: V8IsolateInstanceId,
    },
    /// 传入了无效的 0 号实例代次。 / Caller provided invalid isolate instance id 0.
    InvalidInstanceId,
    /// `OpState` 中缺少宿主安装的 `V8IsolateBinding`。 / `OpState` lacks a host-installed `V8IsolateBinding`.
    MissingOpStateBinding,
    /// 同一线程受控存储发生重入借用。 / Re-entrant borrow detected on a token-gated thread-local cell.
    ReentrantBorrow,
    /// 进程内实例代次计数器已耗尽。 / Process isolate instance id counter has been exhausted.
    InstanceIdExhausted,
}

impl fmt::Display for V8ThreadTokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRegistered => write!(f, "no active V8 isolate registered on current thread"),
            Self::AlreadyRegistered { active_instance } => write!(
                f,
                "current thread already owns active V8 isolate instance {active_instance}"
            ),
            Self::WrongThread {
                expected_instance,
                owner_thread,
                current_thread,
            } => write!(
                f,
                "V8 isolate instance {expected_instance} is owned by {owner_thread:?}, not {current_thread:?}"
            ),
            Self::InstanceMismatch { expected, actual } => write!(
                f,
                "V8 isolate instance mismatch: expected {expected}, active is {actual}"
            ),
            Self::InvalidInstanceId => write!(f, "invalid V8 isolate instance id 0"),
            Self::MissingOpStateBinding => {
                write!(f, "OpState is missing host V8IsolateBinding registration")
            }
            Self::ReentrantBorrow => {
                write!(f, "re-entrant borrow of V8ThreadLocalCell is forbidden")
            }
            Self::InstanceIdExhausted => write!(f, "V8 isolate instance id space exhausted"),
        }
    }
}

impl std::error::Error for V8ThreadTokenError {}

impl From<V8ThreadTokenError> for JsErrorBox {
    fn from(error: V8ThreadTokenError) -> Self {
        JsErrorBox::generic(error.to_string())
    }
}

/// 异步 Worker 回写实体状态时的代次/版本冲突分类。
/// Conflict classification when validating an async worker entity writeback guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritebackConflict {
    /// 实体句柄代次不匹配（实体已销毁或槽位被复用）。 / Entity handle generation mismatch (entity destroyed or slot reused).
    HandleGenerationMismatch { expected: u32, actual: u32 },
    /// 实体业务版本不匹配（已被后续主线程操作更新）。 / Entity business version mismatch (updated by a newer main-thread operation).
    BusinessVersionMismatch { expected: u64, actual: u64 },
}

impl fmt::Display for WritebackConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HandleGenerationMismatch { expected, actual } => write!(
                f,
                "entity writeback handle generation mismatch: expected {expected}, actual {actual}"
            ),
            Self::BusinessVersionMismatch { expected, actual } => write!(
                f,
                "entity writeback business version mismatch: expected {expected}, actual {actual}"
            ),
        }
    }
}

impl std::error::Error for WritebackConflict {}

/// 异步 Worker 回写实体前的句柄代次与业务版本校验凭证。
/// Expected entity handle generation and business version checked before applying an async worker writeback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityWritebackGuard {
    pub handle_generation: u32,
    pub business_version: u64,
}

impl EntityWritebackGuard {
    /// 构造指定句柄代次与业务版本的回写校验凭证。 / Constructs a writeback guard for the given handle generation and business version.
    pub const fn new(handle_generation: u32, business_version: u64) -> Self {
        Self {
            handle_generation,
            business_version,
        }
    }

    /// 核对当前实体的句柄代次与业务版本；任一不匹配时返回明确冲突原因。
    /// Verifies the entity's current handle generation and business version, returning an explicit conflict on mismatch.
    pub const fn verify(
        self,
        actual_generation: u32,
        actual_version: u64,
    ) -> Result<(), WritebackConflict> {
        if self.handle_generation != actual_generation {
            return Err(WritebackConflict::HandleGenerationMismatch {
                expected: self.handle_generation,
                actual: actual_generation,
            });
        }
        if self.business_version != actual_version {
            return Err(WritebackConflict::BusinessVersionMismatch {
                expected: self.business_version,
                actual: actual_version,
            });
        }
        Ok(())
    }
}

/// 仅在已校验的同步 V8 调用边界内借出的线程凭证；编译期保证 `!Send`、`!Sync`、不可外部构造且无法逃逸出 `'op` 作用域。
///
/// Thread-bound token lent only inside a validated synchronous V8 boundary. Compile-time `!Send`, `!Sync`, sealed construction, and invariant `'op` scope prevent cross-thread sharing or escape.
///
/// # 正常用法 / Valid Usage
///
/// ```
/// use tiangz_transport::v8_thread_token::{V8IsolateOwnerGuard, with_v8_thread_token};
///
/// let guard = V8IsolateOwnerGuard::register_current_thread().unwrap();
/// let id = with_v8_thread_token(guard.instance_id(), |token| token.instance_id()).unwrap();
/// assert_eq!(id, guard.instance_id());
/// ```
///
/// # 编译期禁止跨线程发送 / Compile-Fail: Not `Send`
///
/// ```compile_fail,E0277
/// use tiangz_transport::v8_thread_token::V8ThreadToken;
///
/// fn assert_send<T: Send>() {}
/// fn check<'op>() {
///     assert_send::<V8ThreadToken<'op>>();
/// }
/// ```
///
/// ```compile_fail
/// use tiangz_transport::v8_thread_token::{V8IsolateOwnerGuard, with_v8_thread_token};
///
/// let guard = V8IsolateOwnerGuard::register_current_thread().unwrap();
/// let _ = with_v8_thread_token(guard.instance_id(), |token| {
///     std::thread::spawn(move || {
///         let _ = token.instance_id();
///     });
/// });
/// ```
///
/// # 编译期禁止跨线程共享 / Compile-Fail: Not `Sync`
///
/// ```compile_fail,E0277
/// use tiangz_transport::v8_thread_token::V8ThreadToken;
///
/// fn assert_sync<T: Sync>() {}
/// fn check<'op>() {
///     assert_sync::<V8ThreadToken<'op>>();
/// }
/// ```
///
/// # 编译期禁止逃逸出同步调用作用域 / Compile-Fail: Cannot Escape `'op`
///
/// ```compile_fail
/// use tiangz_transport::v8_thread_token::{V8IsolateOwnerGuard, with_v8_thread_token};
///
/// let guard = V8IsolateOwnerGuard::register_current_thread().unwrap();
/// let escaped = with_v8_thread_token(guard.instance_id(), |token| token);
/// let _ = escaped;
/// ```
///
/// # 编译期禁止外部伪造构造 / Compile-Fail: Sealed Construction
///
/// ```compile_fail,E0451
/// use std::marker::PhantomData;
/// use tiangz_transport::v8_thread_token::V8ThreadToken;
///
/// let _forged = V8ThreadToken {
///     instance_id: 1,
///     _scope: PhantomData,
/// };
/// ```
#[derive(Debug)]
pub struct V8ThreadToken<'op> {
    instance_id: V8IsolateInstanceId,
    _scope: PhantomData<(Cell<&'op ()>, Rc<()>)>,
}

impl V8ThreadToken<'_> {
    /// 返回当前已校验 V8 isolate 的单调非零实例代次。 / Returns the validated monotonic non-zero V8 isolate instance id.
    pub fn instance_id(&self) -> V8IsolateInstanceId {
        self.instance_id
    }

    /// 在不扩大生命周期的前提下重借一枚临时凭证，便于在同一同步调用内传给多个按值接收凭证的适配器。
    /// Reborrows a shorter-lived token without extending its scope, allowing multiple by-value adapter calls in one op.
    pub fn reborrow(&self) -> V8ThreadToken<'_> {
        V8ThreadToken {
            instance_id: self.instance_id,
            _scope: PhantomData,
        }
    }

    /// 再次核验宿主登记仍指向本凭证对应的活动实例代次。 / Re-verifies that the host thread registration still points to this token's active isolate instance.
    pub fn verify(&self) -> Result<(), V8ThreadTokenError> {
        verify_active_instance(self.instance_id)
    }
}

/// 宿主 V8 isolate 的线程所有权 RAII 守卫；创建时登记当前线程与唯一实例代次，Drop 时按代次精确注销。
///
/// RAII guard owning a V8 isolate's thread registration. Registers the current thread and a unique monotonic instance id on creation and unregisters it on Drop; compile-time `!Send` and `!Sync`.
///
/// ```compile_fail,E0277
/// use tiangz_transport::v8_thread_token::V8IsolateOwnerGuard;
///
/// fn assert_send<T: Send>() {}
/// fn check() {
///     assert_send::<V8IsolateOwnerGuard>();
/// }
/// ```
///
/// ```compile_fail,E0277
/// use tiangz_transport::v8_thread_token::V8IsolateOwnerGuard;
///
/// fn assert_sync<T: Sync>() {}
/// fn check() {
///     assert_sync::<V8IsolateOwnerGuard>();
/// }
/// ```
#[derive(Debug)]
pub struct V8IsolateOwnerGuard {
    owner_thread: ThreadId,
    instance_id: V8IsolateInstanceId,
    _not_send_sync: PhantomData<Rc<()>>,
}

impl V8IsolateOwnerGuard {
    /// 在当前线程登记一个新的活动 V8 isolate；若当前线程已存在未注销的活动 isolate 则返回错误。
    /// Registers a new active V8 isolate on the current thread; fails if an active isolate is already registered on this thread.
    pub fn register_current_thread() -> Result<Self, V8ThreadTokenError> {
        if let Some(active_instance) = CURRENT_ISOLATE_INSTANCE.with(Cell::get) {
            return Err(V8ThreadTokenError::AlreadyRegistered { active_instance });
        }
        let owner_thread = std::thread::current().id();
        let instance_id = allocate_instance_id()?;
        {
            let mut active = active_isolates()
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            active.insert(instance_id, owner_thread);
        }
        CURRENT_ISOLATE_INSTANCE.with(|slot| slot.set(Some(instance_id)));
        Ok(Self {
            owner_thread,
            instance_id,
            _not_send_sync: PhantomData,
        })
    }

    /// 返回本守卫持有的单调非零实例代次。 / Returns the monotonic non-zero instance id owned by this guard.
    pub fn instance_id(&self) -> V8IsolateInstanceId {
        self.instance_id
    }

    /// 返回登记时的所有者线程标识。 / Returns the ThreadId that owns this isolate registration.
    pub fn owner_thread(&self) -> ThreadId {
        self.owner_thread
    }

    /// 核验本守卫对应实例处于活动状态并在闭包作用域内借出 `V8ThreadToken`。
    /// Validates this guard's active registration and lends a `V8ThreadToken` for the closure scope.
    pub fn with_token<R, F>(&self, f: F) -> Result<R, V8ThreadTokenError>
    where
        F: for<'op> FnOnce(V8ThreadToken<'op>) -> R,
    {
        with_v8_thread_token(self.instance_id, f)
    }
}

impl Drop for V8IsolateOwnerGuard {
    /// 按精确实例代次注销全局表与线程局部登记；即使在线程析构期也不会 panic。
    /// Unregisters the exact instance id from the global table and TLS without panicking during thread teardown.
    fn drop(&mut self) {
        {
            let mut active = active_isolates()
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            active.remove(&self.instance_id);
        }
        if std::thread::current().id() == self.owner_thread {
            let _ = CURRENT_ISOLATE_INSTANCE.try_with(|slot| {
                if slot.get() == Some(self.instance_id) {
                    slot.set(None);
                }
            });
        }
    }
}

/// 存入 `deno_core::OpState` 的宿主 V8 isolate 绑定，将线程登记生命周期与 `JsRuntime` 精确绑定。
/// Host V8 isolate binding stored in `deno_core::OpState`, tying thread registration lifetime directly to `JsRuntime`.
#[derive(Debug)]
pub struct V8IsolateBinding {
    _guard: Option<V8IsolateOwnerGuard>,
    owner_thread: ThreadId,
    instance_id: V8IsolateInstanceId,
}

impl V8IsolateBinding {
    /// 为当前线程登记新 isolate 并返回可放入 `OpState` 的绑定；`JsRuntime` 释放时自动注销。
    /// Registers a new isolate on the current thread and returns an `OpState` binding that unregisters when `JsRuntime` drops.
    pub fn register_current_thread() -> Result<Self, V8ThreadTokenError> {
        Ok(Self::from_guard(
            V8IsolateOwnerGuard::register_current_thread()?,
        ))
    }

    /// 接管既有 `V8IsolateOwnerGuard` 并构造 `OpState` 绑定。
    /// Wraps an existing `V8IsolateOwnerGuard` into an `OpState` binding that owns its drop unregistration.
    pub fn from_guard(guard: V8IsolateOwnerGuard) -> Self {
        let owner_thread = guard.owner_thread();
        let instance_id = guard.instance_id();
        Self {
            _guard: Some(guard),
            owner_thread,
            instance_id,
        }
    }

    /// 返回绑定对应的实例代次。 / Returns the bound isolate instance id.
    pub fn instance_id(&self) -> V8IsolateInstanceId {
        self.instance_id
    }

    /// 返回绑定对应的所有者线程标识。 / Returns the bound owner ThreadId.
    pub fn owner_thread(&self) -> ThreadId {
        self.owner_thread
    }
}

/// 只读查询当前线程已登记的活动 V8 isolate 代次；不借出访问凭证。
/// Read-only query returning the current thread's active registered V8 isolate instance id without lending a token.
pub fn current_v8_isolate_instance() -> Option<V8IsolateInstanceId> {
    CURRENT_ISOLATE_INSTANCE.with(Cell::get)
}

/// 核验当前线程已登记且活动实例代次等于 `expected_instance`，随后在同步闭包作用域内借出 `V8ThreadToken<'op>`。
/// Validates that the current thread owns active isolate `expected_instance`, then lends `V8ThreadToken<'op>` for the synchronous closure scope.
pub fn with_v8_thread_token<R, F>(
    expected_instance: V8IsolateInstanceId,
    f: F,
) -> Result<R, V8ThreadTokenError>
where
    F: for<'op> FnOnce(V8ThreadToken<'op>) -> R,
{
    verify_active_instance(expected_instance)?;
    let token = V8ThreadToken {
        instance_id: expected_instance,
        _scope: PhantomData,
    };
    Ok(f(token))
}

/// 从 `deno_core::OpState` 读取 `V8IsolateBinding`，双重核验 `ThreadId` 与宿主当前线程实例代次后借出 `V8ThreadToken<'op>`。
/// Reads `V8IsolateBinding` from `deno_core::OpState`, double-checks both `ThreadId` and host thread instance id, and lends `V8ThreadToken<'op>`.
pub fn with_v8_op_token<R, F>(state: &OpState, f: F) -> Result<R, V8ThreadTokenError>
where
    F: for<'op> FnOnce(V8ThreadToken<'op>) -> R,
{
    let binding = state
        .try_borrow::<V8IsolateBinding>()
        .ok_or(V8ThreadTokenError::MissingOpStateBinding)?;
    let current_thread = std::thread::current().id();
    if binding.owner_thread != current_thread {
        return Err(V8ThreadTokenError::WrongThread {
            expected_instance: binding.instance_id,
            owner_thread: binding.owner_thread,
            current_thread,
        });
    }
    with_v8_thread_token(binding.instance_id, f)
}

/// 仅允许凭有效 `V8ThreadToken` 按实例代次隔离访问的线程局部存储单元格；先校验宿主登记再接触内部 TLS，且在 isolate 换代时自动丢弃旧代数据。
/// Thread-local storage cell gated by `V8ThreadToken` and isolated per isolate generation; verifies host registration before touching TLS and discards stale data across isolate instances.
pub struct V8ThreadLocalCell<T> {
    state: RefCell<Option<(V8IsolateInstanceId, T)>>,
}

impl<T> V8ThreadLocalCell<T> {
    /// 创建空的受控线程局部存储单元格（`const fn`，可直接用于 `thread_local!`）。
    /// Creates an empty token-gated thread-local cell (`const fn` for direct use inside `thread_local!`).
    pub const fn new() -> Self {
        Self {
            state: RefCell::new(None),
        }
    }

    /// 先校验凭证再以只读引用访问当前实例代次对应的存储；若尚未初始化或属于旧代则按 `init` 初始化新代存储。
    /// Verifies the token, then borrows the current isolate's store immutably, initializing a fresh value if empty or from an older isolate.
    pub fn with<R>(
        &self,
        token: &V8ThreadToken<'_>,
        init: impl FnOnce() -> T,
        f: impl FnOnce(&T) -> R,
    ) -> Result<R, V8ThreadTokenError> {
        token.verify()?;
        let instance_id = token.instance_id();
        {
            let mut guard = self
                .state
                .try_borrow_mut()
                .map_err(|_| V8ThreadTokenError::ReentrantBorrow)?;
            let needs_init = !matches!(guard.as_ref(), Some((id, _)) if *id == instance_id);
            if needs_init {
                *guard = Some((instance_id, init()));
            }
        }
        let guard = self
            .state
            .try_borrow()
            .map_err(|_| V8ThreadTokenError::ReentrantBorrow)?;
        let (_, value) = guard
            .as_ref()
            .expect("V8ThreadLocalCell must be initialized for current instance");
        Ok(f(value))
    }

    /// 先校验凭证再以可变引用访问当前实例代次对应的存储；若尚未初始化或属于旧代则按 `init` 初始化新代存储。
    /// Verifies the token, then borrows the current isolate's store mutably, initializing a fresh value if empty or from an older isolate.
    pub fn with_mut<R>(
        &self,
        token: &V8ThreadToken<'_>,
        init: impl FnOnce() -> T,
        f: impl FnOnce(&mut T) -> R,
    ) -> Result<R, V8ThreadTokenError> {
        token.verify()?;
        let instance_id = token.instance_id();
        let mut guard = self
            .state
            .try_borrow_mut()
            .map_err(|_| V8ThreadTokenError::ReentrantBorrow)?;
        let needs_init = !matches!(guard.as_ref(), Some((id, _)) if *id == instance_id);
        if needs_init {
            *guard = Some((instance_id, init()));
        }
        let (_, value) = guard
            .as_mut()
            .expect("V8ThreadLocalCell must be initialized for current instance");
        Ok(f(value))
    }

    /// 先校验凭证再只读访问已存在的当前代存储（不会为只读/空集合查询隐式初始化默认存储，并会自动清除旧代残留）。
    /// Verifies the token before reading an existing current-instance store without lazily initializing on empty queries, clearing stale prior-instance state.
    pub fn with_existing<R>(
        &self,
        token: &V8ThreadToken<'_>,
        f: impl FnOnce(Option<&T>) -> R,
    ) -> Result<R, V8ThreadTokenError> {
        token.verify()?;
        let instance_id = token.instance_id();
        let stale = {
            let guard = self
                .state
                .try_borrow()
                .map_err(|_| V8ThreadTokenError::ReentrantBorrow)?;
            matches!(guard.as_ref(), Some((id, _)) if *id != instance_id)
        };
        if stale {
            let mut guard = self
                .state
                .try_borrow_mut()
                .map_err(|_| V8ThreadTokenError::ReentrantBorrow)?;
            if matches!(guard.as_ref(), Some((id, _)) if *id != instance_id) {
                *guard = None;
            }
        }
        let guard = self
            .state
            .try_borrow()
            .map_err(|_| V8ThreadTokenError::ReentrantBorrow)?;
        let current = match guard.as_ref() {
            Some((id, value)) if *id == instance_id => Some(value),
            _ => None,
        };
        Ok(f(current))
    }

    /// 先校验凭证再主动清空当前线程单元格（用于显式销毁或测试收尾）。
    /// Verifies the token and explicitly clears the thread-local cell for teardown or testing.
    pub fn clear(&self, token: &V8ThreadToken<'_>) -> Result<bool, V8ThreadTokenError> {
        token.verify()?;
        let mut guard = self
            .state
            .try_borrow_mut()
            .map_err(|_| V8ThreadTokenError::ReentrantBorrow)?;
        Ok(guard.take().is_some())
    }
}

impl<T> Default for V8ThreadLocalCell<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deno_core::{JsRuntime, RuntimeOptions, op2};

    #[test]
    fn valid_same_thread_same_instance_lends_token_and_reborrow() {
        assert_eq!(current_v8_isolate_instance(), None);
        let guard = V8IsolateOwnerGuard::register_current_thread().unwrap();
        let id = guard.instance_id();
        assert!(id > 0);
        assert_eq!(current_v8_isolate_instance(), Some(id));
        assert_eq!(guard.owner_thread(), std::thread::current().id());

        let observed = with_v8_thread_token(id, |token| {
            let reborrowed = token.reborrow();
            assert_eq!(reborrowed.instance_id(), id);
            reborrowed.verify().unwrap();
            token.instance_id()
        })
        .unwrap();
        assert_eq!(observed, id);

        let via_guard = guard.with_token(|token| token.instance_id()).unwrap();
        assert_eq!(via_guard, id);

        drop(guard);
        assert_eq!(current_v8_isolate_instance(), None);
    }

    #[test]
    fn rejects_unregistered_zero_duplicate_wrong_instance_and_post_drop() {
        assert_eq!(
            with_v8_thread_token(0, |_| ()),
            Err(V8ThreadTokenError::InvalidInstanceId)
        );
        assert_eq!(
            with_v8_thread_token(42, |_| ()),
            Err(V8ThreadTokenError::NotRegistered)
        );

        let guard1 = V8IsolateOwnerGuard::register_current_thread().unwrap();
        let id1 = guard1.instance_id();

        assert_eq!(
            V8IsolateOwnerGuard::register_current_thread().unwrap_err(),
            V8ThreadTokenError::AlreadyRegistered {
                active_instance: id1,
            }
        );
        assert_eq!(
            with_v8_thread_token(id1 + 999, |_| ()),
            Err(V8ThreadTokenError::InstanceMismatch {
                expected: id1 + 999,
                actual: id1,
            })
        );

        drop(guard1);
        assert_eq!(
            with_v8_thread_token(id1, |_| ()),
            Err(V8ThreadTokenError::NotRegistered)
        );

        // 同线程顺序重建 isolate 必须获得严格递增的新代次，且拒绝旧代。
        // Sequential isolate recreation on the same thread gets a strictly higher instance id and rejects stale ids.
        let guard2 = V8IsolateOwnerGuard::register_current_thread().unwrap();
        let id2 = guard2.instance_id();
        assert!(id2 > id1);
        assert_eq!(
            with_v8_thread_token(id1, |_| ()),
            Err(V8ThreadTokenError::InstanceMismatch {
                expected: id1,
                actual: id2,
            })
        );
        assert_eq!(
            with_v8_thread_token(id2, |token| token.instance_id()),
            Ok(id2)
        );
    }

    #[test]
    fn rejects_cross_thread_access_with_wrong_thread_error() {
        let guard = V8IsolateOwnerGuard::register_current_thread().unwrap();
        let id = guard.instance_id();
        let owner = std::thread::current().id();

        let result = std::thread::spawn(move || {
            let worker_tid = std::thread::current().id();
            // 1) 未登记的工作线程调用目标实例 -> WrongThread。
            // 1) Unregistered worker thread asking for owner's active instance -> WrongThread.
            let err_unregistered = with_v8_thread_token(id, |_| ()).unwrap_err();
            assert_eq!(
                err_unregistered,
                V8ThreadTokenError::WrongThread {
                    expected_instance: id,
                    owner_thread: owner,
                    current_thread: worker_tid,
                }
            );
            // 2) 即使另一线程拥有自己的独立 isolate，请求主线程实例仍返回 WrongThread。
            // 2) Even if another thread owns its own isolate, requesting the first thread's instance still yields WrongThread.
            let other_guard = V8IsolateOwnerGuard::register_current_thread().unwrap();
            assert_ne!(other_guard.instance_id(), id);
            let err_other = with_v8_thread_token(id, |_| ()).unwrap_err();
            assert_eq!(
                err_other,
                V8ThreadTokenError::WrongThread {
                    expected_instance: id,
                    owner_thread: owner,
                    current_thread: worker_tid,
                }
            );
            other_guard.with_token(|token| token.instance_id()).unwrap()
        })
        .join()
        .unwrap();
        assert!(result > id);
    }

    #[test]
    fn thread_local_cell_isolates_instances_gates_empty_queries_and_detects_mid_scope_drop() {
        thread_local! {
            static TEST_STORE: V8ThreadLocalCell<Vec<u32>> = const { V8ThreadLocalCell::new() };
        }

        let guard1 = V8IsolateOwnerGuard::register_current_thread().unwrap();
        guard1
            .with_token(|token| {
                TEST_STORE.with(|cell| {
                    // 空集合查询先校验凭证且不隐式初始化存储。
                    // Empty query checks token first without lazily allocating store.
                    let empty = cell
                        .with_existing(&token, |store| store.map(Vec::len))
                        .unwrap();
                    assert_eq!(empty, None);
                    cell.with_mut(&token, Vec::new, |store| store.push(77))
                        .unwrap();
                    let len = cell
                        .with(&token, Vec::new, |store| {
                            assert_eq!(store.as_slice(), &[77]);
                            // 重入借用返回明确错误而不 panic。
                            // Re-entrant borrow returns an explicit error instead of panicking.
                            assert_eq!(
                                cell.with_mut(&token, Vec::new, |_| ()),
                                Err(V8ThreadTokenError::ReentrantBorrow)
                            );
                            store.len()
                        })
                        .unwrap();
                    assert_eq!(len, 1);
                });
            })
            .unwrap();

        // 若守卫在闭包中途被提前 drop，再次借用受控存储也必须立即拒绝。
        // If the owner guard is dropped mid-closure, subsequent cell access must fail immediately.
        let id1 = guard1.instance_id();
        let mid_drop_err = with_v8_thread_token(id1, |token| {
            drop(guard1);
            TEST_STORE.with(|cell| cell.with_existing(&token, |_| ()))
        })
        .unwrap();
        assert_eq!(mid_drop_err, Err(V8ThreadTokenError::NotRegistered));

        // 换代新 isolate 不得看见旧 isolate 写入的 TLS 数据。
        // A fresh isolate instance must never observe stale TLS data from a prior instance.
        let guard2 = V8IsolateOwnerGuard::register_current_thread().unwrap();
        guard2
            .with_token(|token| {
                TEST_STORE.with(|cell| {
                    let existing = cell
                        .with_existing(&token, |store| store.map(Vec::len))
                        .unwrap();
                    assert_eq!(existing, None);
                    let fresh = cell.with(&token, Vec::new, Vec::len).unwrap();
                    assert_eq!(fresh, 0);
                    assert!(cell.clear(&token).unwrap());
                });
            })
            .unwrap();
    }

    #[test]
    fn writeback_guard_checks_handle_generation_and_business_version() {
        let guard = EntityWritebackGuard::new(3, 12);
        assert_eq!(guard.verify(3, 12), Ok(()));
        assert_eq!(
            guard.verify(4, 12),
            Err(WritebackConflict::HandleGenerationMismatch {
                expected: 3,
                actual: 4,
            })
        );
        assert_eq!(
            guard.verify(3, 13),
            Err(WritebackConflict::BusinessVersionMismatch {
                expected: 12,
                actual: 13,
            })
        );
    }

    #[test]
    fn op_state_token_rejects_missing_wrong_instance_and_wrong_thread_bindings() {
        let missing_state = OpState::new(None);
        assert_eq!(
            with_v8_op_token(&missing_state, |_| ()),
            Err(V8ThreadTokenError::MissingOpStateBinding)
        );

        let guard = V8IsolateOwnerGuard::register_current_thread().unwrap();
        let active_id = guard.instance_id();

        // 伪造/过期实例 OpState（未持有有效匹配代次）在同线程被拒绝。
        // Forged/stale-instance OpState on the same thread is rejected with InstanceMismatch.
        let mut stale_state = OpState::new(None);
        stale_state.put(V8IsolateBinding {
            _guard: None,
            owner_thread: std::thread::current().id(),
            instance_id: active_id + 10,
        });
        assert_eq!(
            with_v8_op_token(&stale_state, |_| ()),
            Err(V8ThreadTokenError::InstanceMismatch {
                expected: active_id + 10,
                actual: active_id,
            })
        );

        // 伪造跨线程 OpState 被拒绝为 WrongThread。
        // Forged cross-thread OpState is rejected with WrongThread.
        let foreign_tid = std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap();
        let mut wrong_thread_state = OpState::new(None);
        wrong_thread_state.put(V8IsolateBinding {
            _guard: None,
            owner_thread: foreign_tid,
            instance_id: active_id,
        });
        assert_eq!(
            with_v8_op_token(&wrong_thread_state, |_| ()),
            Err(V8ThreadTokenError::WrongThread {
                expected_instance: active_id,
                owner_thread: foreign_tid,
                current_thread: std::thread::current().id(),
            })
        );
    }

    #[test]
    fn real_js_runtime_op_borrows_token_and_auto_unregisters_on_drop() {
        #[op2(fast)]
        fn op_test_borrow_token(state: &mut OpState) -> Result<f64, JsErrorBox> {
            let instance_id = with_v8_op_token(state, |token| token.instance_id())?;
            Ok(instance_id as f64)
        }

        deno_core::extension!(v8_token_test_ext, ops = [op_test_borrow_token]);

        // 1) 未安装 V8IsolateBinding 的 bare JsRuntime 必须拒绝。
        // 1) Bare JsRuntime without V8IsolateBinding must fail with MissingOpStateBinding.
        {
            let mut bare = JsRuntime::new(RuntimeOptions {
                extensions: vec![v8_token_test_ext::init()],
                ..Default::default()
            });
            bare.execute_script(
                "missing-binding",
                r#"
                let err = "";
                try { Deno.core.ops.op_test_borrow_token(); } catch (e) { err = String(e); }
                if (!err.includes("missing host V8IsolateBinding")) throw new Error("unexpected: " + err);
                "#,
            )
            .unwrap();
        }

        // 2) 安装 V8IsolateBinding 的 JsRuntime 在 op 内成功借出凭证，drop 后自动注销且下次重建代次递增。
        // 2) JsRuntime with V8IsolateBinding lends a valid token inside the op, auto-unregisters on drop, and increments id on rebuild.
        let id1 = {
            let binding = V8IsolateBinding::register_current_thread().unwrap();
            let expected = binding.instance_id();
            let mut runtime = JsRuntime::new(RuntimeOptions {
                extensions: vec![v8_token_test_ext::init()],
                ..Default::default()
            });
            runtime.op_state().borrow_mut().put(binding);
            runtime
                .execute_script(
                    "valid-binding",
                    format!(
                        r#"
                        const observed = Deno.core.ops.op_test_borrow_token();
                        if (observed !== {expected}) throw new Error("expected {expected}, got " + observed);
                        "#
                    ),
                )
                .unwrap();
            expected
        };
        assert_eq!(current_v8_isolate_instance(), None);
        assert_eq!(
            with_v8_thread_token(id1, |_| ()),
            Err(V8ThreadTokenError::NotRegistered)
        );

        let id2 = {
            let binding = V8IsolateBinding::register_current_thread().unwrap();
            let expected = binding.instance_id();
            assert!(expected > id1);
            let mut runtime = JsRuntime::new(RuntimeOptions {
                extensions: vec![v8_token_test_ext::init()],
                ..Default::default()
            });
            runtime.op_state().borrow_mut().put(binding);
            runtime
                .execute_script(
                    "recreated-binding",
                    format!(
                        r#"
                        const observed = Deno.core.ops.op_test_borrow_token();
                        if (observed !== {expected}) throw new Error("expected {expected}, got " + observed);
                        "#
                    ),
                )
                .unwrap();
            expected
        };
        assert!(id2 > id1);
        assert_eq!(current_v8_isolate_instance(), None);
    }
}
