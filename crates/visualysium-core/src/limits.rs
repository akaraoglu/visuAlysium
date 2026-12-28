use crate::{CoreError, LimitKind};
use std::sync::{Arc, Mutex};

/// An immutable codec result whose allocation cannot escape its pool charge.
/// Only a borrowed slice is exposed; copying creates a separate caller-owned allocation.
#[derive(Debug)]
pub struct OwnedBuffer<T> {
    values: Vec<T>,
    _reservation: Reservation,
}
impl<T> OwnedBuffer<T> {
    pub fn new(values: Vec<T>, reservation: Reservation) -> Result<Self, CoreError> {
        let bytes = values
            .capacity()
            .checked_mul(std::mem::size_of::<T>())
            .ok_or(CoreError::SizeOverflow)?;
        if bytes > reservation.bytes {
            return Err(CoreError::InvalidParameter("buffer reservation"));
        }
        Ok(Self {
            values,
            _reservation: reservation,
        })
    }
}
impl<T> std::ops::Deref for OwnedBuffer<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.values
    }
}
impl<T> AsRef<[T]> for OwnedBuffer<T> {
    fn as_ref(&self) -> &[T] {
        &self.values
    }
}
impl<T: PartialEq> PartialEq for OwnedBuffer<T> {
    fn eq(&self, other: &Self) -> bool {
        self.values == other.values
    }
}
impl<T: PartialEq> PartialEq<Vec<T>> for OwnedBuffer<T> {
    fn eq(&self, other: &Vec<T>) -> bool {
        &self.values == other
    }
}
impl<T: serde::Serialize> serde::Serialize for OwnedBuffer<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.values.serialize(serializer)
    }
}

#[derive(Clone, Debug)]
pub struct DecodePool(Arc<(Mutex<(usize, usize)>, std::sync::Condvar)>);
pub struct DecodePermit(DecodePool);
impl DecodePool {
    fn new() -> Self {
        Self(Arc::new((Mutex::new((0, 2)), std::sync::Condvar::new())))
    }
    pub fn configure(&self, limit: usize) -> Result<(), CoreError> {
        if !(1..=2).contains(&limit) {
            return Err(CoreError::InvalidParameter("decode concurrency"));
        }
        let mut state = self
            .0
             .0
            .lock()
            .map_err(|_| CoreError::InvalidParameter("decode lock"))?;
        state.1 = state.1.min(limit);
        Ok(())
    }
    pub fn acquire(&self) -> Result<DecodePermit, CoreError> {
        self.acquire_cancel(&crate::CancelToken::default())
    }
    pub fn acquire_cancel(&self, cancel: &crate::CancelToken) -> Result<DecodePermit, CoreError> {
        let mut state = self
            .0
             .0
            .lock()
            .map_err(|_| CoreError::InvalidParameter("decode lock"))?;
        while state.0 >= state.1 {
            cancel.check()?;
            state = self
                .0
                 .1
                .wait_timeout(state, std::time::Duration::from_millis(10))
                .map_err(|_| CoreError::InvalidParameter("decode lock"))?
                .0;
        }
        cancel.check()?;
        state.0 += 1;
        Ok(DecodePermit(self.clone()))
    }
}
impl Drop for DecodePermit {
    fn drop(&mut self) {
        self.0 .0 .0.lock().expect("decode lock").0 -= 1;
        self.0 .0 .1.notify_one();
    }
}

/// Caller-selected ceilings. Validation does not allocate or reserve memory.
#[derive(Debug, Clone)]
pub struct ResourceLimits {
    resources: Resources,
    max_pixels: u64,
    max_buffer_bytes: usize,
    max_input_bytes: usize,
}

impl ResourceLimits {
    pub fn new(
        max_pixels: u64,
        max_buffer_bytes: usize,
        max_input_bytes: usize,
    ) -> Result<Self, CoreError> {
        if max_pixels == 0 || max_buffer_bytes == 0 || max_input_bytes == 0 {
            return Err(CoreError::InvalidParameter(
                "resource limits must be nonzero",
            ));
        }
        Ok(Self {
            resources: Resources::default(),
            max_pixels,
            max_buffer_bytes,
            max_input_bytes,
        })
    }
    pub fn resources(&self) -> &Resources {
        &self.resources
    }
    pub fn with_resources(mut self, resources: Resources) -> Self {
        self.resources = resources;
        self
    }

    pub fn check_input(&self, length: usize) -> Result<(), CoreError> {
        if length > self.max_input_bytes {
            return Err(CoreError::ResourceLimit(LimitKind::InputBytes));
        }
        Ok(())
    }

    pub fn check_buffer(&self, length: usize) -> Result<(), CoreError> {
        if length > self.max_buffer_bytes {
            return Err(CoreError::ResourceLimit(LimitKind::BufferBytes));
        }
        Ok(())
    }
    pub(crate) fn check_dimensions(&self, width: u32, height: u32) -> Result<(), CoreError> {
        if width == 0 || height == 0 {
            return Err(CoreError::InvalidParameter("image dimensions"));
        }
        if u64::from(width) * u64::from(height) > self.max_pixels {
            return Err(CoreError::ResourceLimit(LimitKind::Pixels));
        }
        Ok(())
    }

    /// Returns the checked size of a tightly packed image, in bytes.
    pub fn image_bytes(
        &self,
        width: u32,
        height: u32,
        channels: usize,
        bytes_per_channel: usize,
    ) -> Result<usize, CoreError> {
        if width == 0 || height == 0 || channels == 0 || bytes_per_channel == 0 {
            return Err(CoreError::InvalidParameter(
                "image dimensions and sample size",
            ));
        }
        let pixels = u64::from(width) * u64::from(height);
        if pixels > self.max_pixels {
            return Err(CoreError::ResourceLimit(LimitKind::Pixels));
        }
        let bytes = usize::try_from(pixels)
            .ok()
            .and_then(|n| n.checked_mul(channels))
            .and_then(|n| n.checked_mul(bytes_per_channel))
            .ok_or(CoreError::SizeOverflow)?;
        if bytes > self.max_buffer_bytes {
            return Err(CoreError::ResourceLimit(LimitKind::BufferBytes));
        }
        Ok(bytes)
    }
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            resources: Resources::default(),
            max_pixels: 1_000_000_000,
            max_buffer_bytes: 2 * 1024 * 1024 * 1024,
            max_input_bytes: 16 * 1024 * 1024 * 1024,
        }
    }
}

/// A shared aggregate pool. Reservations are acquired in one operation and live
/// as long as the retained allocation, including clones of its immutable owner.
#[derive(Clone, Debug)]
pub struct ResourcePool(Arc<Mutex<PoolState>>);
#[derive(Debug)]
struct PoolState {
    parent: Option<ResourcePool>,
    admission: Option<Reservation>,
    limit: usize,
    used: usize,
    peak: usize,
}
#[derive(Debug)]
pub struct Reservation {
    _parent: Option<Box<Reservation>>,
    pool: ResourcePool,
    bytes: usize,
}
impl Reservation {
    // Reunite a returned allocation with unused admission without changing
    // aggregate usage in any ancestor pool.
    fn absorb(&mut self, mut returned: Reservation) {
        debug_assert!(Arc::ptr_eq(&self.pool.0, &returned.pool.0));
        self.bytes += returned.bytes;
        returned.bytes = 0;
        if let Some(parent) = returned._parent.take() {
            self._parent
                .as_mut()
                .expect("reservation ancestry")
                .absorb(*parent);
        }
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    pub(crate) fn belongs_to(&self, pool: &ResourcePool) -> bool {
        Arc::ptr_eq(&self.pool.0, &pool.0)
            || self._parent.as_ref().is_some_and(|r| r.belongs_to(pool))
    }
    pub fn split(&mut self, bytes: usize) -> Result<Self, CoreError> {
        if bytes > self.bytes {
            return Err(CoreError::ResourceLimit(LimitKind::BufferBytes));
        }
        let parent = self
            ._parent
            .as_mut()
            .map(|p| p.split(bytes).map(Box::new))
            .transpose()?;
        self.bytes -= bytes;
        Ok(Self {
            pool: self.pool.clone(),
            bytes,
            _parent: parent,
        })
    }
}
impl ResourcePool {
    pub(crate) fn same_root(&self, other: &Self) -> bool {
        fn root(p: &ResourcePool) -> ResourcePool {
            match p.0.lock().expect("pool").parent.clone() {
                Some(parent) => root(&parent),
                None => p.clone(),
            }
        }
        Arc::ptr_eq(&root(self).0, &root(other).0)
    }
    pub fn new(limit: usize) -> Result<Self, CoreError> {
        if limit == 0 {
            return Err(CoreError::InvalidParameter("pool limit"));
        }
        Ok(Self(Arc::new(Mutex::new(PoolState {
            parent: None,
            admission: None,
            limit,
            used: 0,
            peak: 0,
        }))))
    }
    pub fn bounded_by(limit: usize, parent: ResourcePool) -> Result<Self, CoreError> {
        let pool = Self::new(limit)?;
        pool.0.lock().expect("pool").parent = Some(parent);
        Ok(pool)
    }
    /// Admit the whole task before dispatch, then transfer that charge to its
    /// allocations. Returned temporary allocations replenish admission.
    pub(crate) fn admitted_by(limit: usize, parent: ResourcePool) -> Result<Self, CoreError> {
        let admission = parent.reserve(limit)?;
        let pool = Self::bounded_by(limit, parent)?;
        pool.0.lock().expect("pool").admission = Some(admission);
        Ok(pool)
    }
    pub(crate) fn release_admission(&self) {
        let admission = self.0.lock().expect("pool").admission.take();
        drop(admission);
    }
    pub fn reserve(&self, bytes: usize) -> Result<Reservation, CoreError> {
        let mut p = self
            .0
            .lock()
            .map_err(|_| CoreError::InvalidParameter("pool lock"))?;
        let used = p.used.checked_add(bytes).ok_or(CoreError::SizeOverflow)?;
        if used > p.limit {
            return Err(CoreError::ResourceLimit(LimitKind::BufferBytes));
        }
        let parent = if let Some(admission) = &mut p.admission {
            Some(Box::new(admission.split(bytes)?))
        } else {
            p.parent
                .as_ref()
                .map(|parent| parent.reserve(bytes).map(Box::new))
                .transpose()?
        };
        p.used = used;
        p.peak = p.peak.max(used);
        Ok(Reservation {
            _parent: parent,
            pool: self.clone(),
            bytes,
        })
    }
    pub fn used(&self) -> usize {
        self.0.lock().expect("pool lock").used
    }
    pub fn available(&self) -> usize {
        let state = self.0.lock().expect("pool lock");
        state.limit.saturating_sub(state.used)
    }
    pub fn peak(&self) -> usize {
        self.0.lock().expect("pool lock").peak
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if let Ok(mut p) = self.pool.0.lock() {
            p.used -= self.bytes;
            if let (Some(admission), Some(parent)) = (&mut p.admission, self._parent.take()) {
                admission.absorb(*parent);
            }
        }
    }
}

/// All allocation domains belonging to one editing session.
#[derive(Clone, Debug)]
pub struct Resources {
    pub cpu: ResourcePool,
    pub scratch: ResourcePool,
    pub gpu: ResourcePool,
    pub ui: ResourcePool,
    pub decode: DecodePool,
}
impl Resources {
    pub fn new(cpu: usize, scratch: usize, gpu: usize, ui: usize) -> Result<Self, CoreError> {
        Ok(Self {
            cpu: ResourcePool::new(cpu)?,
            scratch: ResourcePool::new(scratch)?,
            gpu: ResourcePool::new(gpu)?,
            ui: ResourcePool::new(ui)?,
            decode: DecodePool::new(),
        })
    }
}
impl Default for Resources {
    fn default() -> Self {
        static SHARED: std::sync::OnceLock<Resources> = std::sync::OnceLock::new();
        SHARED
            .get_or_init(|| {
                Self::new(
                    2 * 1024 * 1024 * 1024,
                    768 * 1024 * 1024,
                    512 * 1024 * 1024,
                    256 * 1024 * 1024,
                )
                .expect("default resources")
            })
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admitted_partition_recycles_temporaries_and_releases_only_unused_capacity() {
        let session = ResourcePool::new(1024).unwrap();
        let renderer = ResourcePool::bounded_by(1024, session.clone()).unwrap();
        let task = ResourcePool::admitted_by(1024, renderer.clone()).unwrap();
        assert_eq!(session.used(), 1024);
        let mut output = task.reserve(700).unwrap();
        let alias = output.split(200).unwrap();
        for _ in 0..2 {
            let input = task.reserve(324).unwrap();
            assert_eq!(session.used(), 1024);
            assert!(task.reserve(1).is_err());
            drop(input);
        }
        task.release_admission();
        assert_eq!(session.used(), 700);
        assert_eq!(renderer.used(), 700);
        drop(task);
        drop(output);
        assert_eq!(session.used(), 200);
        drop(alias);
        assert_eq!(session.used(), 0);
        assert_eq!(renderer.used(), 0);
        assert_eq!(session.peak(), 1024);
    }

    #[test]
    fn inclusive_limits_and_separate_budgets() {
        let limits = ResourceLimits::new(6, 48, 10).unwrap();
        assert_eq!(limits.image_bytes(3, 2, 4, 2), Ok(48));
        assert_eq!(limits.check_input(10), Ok(()));
        assert_eq!(
            limits.check_input(11),
            Err(CoreError::ResourceLimit(LimitKind::InputBytes))
        );
        assert_eq!(
            limits.image_bytes(7, 1, 1, 1),
            Err(CoreError::ResourceLimit(LimitKind::Pixels))
        );
        assert_eq!(
            limits.image_bytes(3, 2, 4, 4),
            Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
        );
    }

    #[test]
    fn rejects_zero_and_overflow_before_allocation() {
        assert!(ResourceLimits::new(0, 10, 10).is_err());
        assert!(ResourceLimits::new(10, 0, 10).is_err());
        assert!(ResourceLimits::new(10, 10, 0).is_err());
        let limits = ResourceLimits::new(u64::MAX, usize::MAX, usize::MAX).unwrap();
        for (w, h, c, b) in [(0, 1, 1, 1), (1, 0, 1, 1), (1, 1, 0, 1), (1, 1, 1, 0)] {
            assert!(matches!(
                limits.image_bytes(w, h, c, b),
                Err(CoreError::InvalidParameter(_))
            ));
        }
        assert_eq!(
            limits.image_bytes(u32::MAX, u32::MAX, usize::MAX, 4),
            Err(CoreError::SizeOverflow)
        );
    }
}
