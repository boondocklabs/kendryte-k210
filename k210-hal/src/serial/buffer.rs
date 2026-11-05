use core::task::Waker;

pub(crate) struct Ring<const N: usize> {
    bytes: [u8; N],
    head: usize,
    len: usize,
}
impl<const N: usize> Ring<N> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            head: 0,
            len: 0,
        }
    }
    pub fn push(&mut self, byte: u8) -> bool {
        if self.len == N {
            return false;
        }
        self.bytes[(self.head + self.len) % N] = byte;
        self.len += 1;
        true
    }
    pub fn pop(&mut self) -> Option<u8> {
        if self.len == 0 {
            return None;
        }
        let byte = self.bytes[self.head];
        self.head = (self.head + 1) % N;
        self.len -= 1;
        Some(byte)
    }
}

pub(crate) fn register(slot: &mut Option<Waker>, waker: &Waker) {
    if !slot.as_ref().is_some_and(|old| old.will_wake(waker)) {
        *slot = Some(waker.clone());
    }
}

/// FIFO admission is based on an observed empty interrupt, not successive
/// full-bit samples whose visibility can lag a preceding MMIO write.
pub(super) struct TxCredit {
    empty: bool,
}
impl TxCredit {
    pub const fn new() -> Self {
        Self { empty: false }
    }
    pub fn on_empty(&mut self) {
        self.empty = true;
    }
    pub fn is_empty(&self) -> bool {
        self.empty
    }
    pub fn admit(&mut self, requested: usize) -> usize {
        if !self.empty || requested == 0 {
            return 0;
        }
        self.empty = false;
        requested.min(8)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
        task::Wake,
    };
    struct Count(AtomicUsize);
    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    #[test]
    fn full_ring_retains_oldest_bytes_and_wraps_without_loss() {
        let mut q = Ring::<3>::new();
        assert_eq!(q.pop(), None);
        for b in [1, 2, 3] {
            assert!(q.push(b));
        }
        assert!(!q.push(9));
        assert_eq!(q.pop(), Some(1));
        assert!(q.push(4));
        for b in [2, 3, 4] {
            assert_eq!(q.pop(), Some(b));
        }
        assert_eq!(q.pop(), None);
    }
    #[test]
    fn cancelled_waiter_is_replaced_by_the_next_task() {
        let old = Arc::new(Count(AtomicUsize::new(0)));
        let new = Arc::new(Count(AtomicUsize::new(0)));
        let mut slot = None;
        register(&mut slot, &Waker::from(old.clone()));
        register(&mut slot, &Waker::from(new.clone()));
        slot.take().unwrap().wake();
        assert_eq!(old.0.load(Ordering::Relaxed), 0);
        assert_eq!(new.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn tx_never_overcommits_a_fifo_between_empty_interrupts() {
        // A hardware model may report not-full before a preceding write has
        // propagated. Admissions must remain bounded independently of that bit.
        let mut credit = TxCredit::new();
        assert_eq!(credit.admit(32), 0); // inherited startup TX may still drain
        let mut delivered = std::vec::Vec::new();
        let expected: std::vec::Vec<_> = (0..37).collect();
        while delivered.len() < expected.len() {
            credit.on_empty();
            let accepted = credit.admit(expected.len() - delivered.len());
            assert!(accepted <= 8);
            let start = delivered.len();
            delivered.extend_from_slice(&expected[start..start + accepted]);
            assert_eq!(credit.admit(32), 0); // no optimistic refill
            assert!(!credit.is_empty());
        }
        assert_eq!(delivered, expected);
        credit.on_empty();
        assert_eq!(credit.admit(0), 0);
        assert!(credit.is_empty());
    }
}
