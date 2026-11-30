#![no_std]
#![forbid(unsafe_code)]
//! Round-robin scheduling policy; not a CPU context switcher.
pub mod lifecycle;
pub mod ipc;
pub mod tasks;
mod deadlines;
pub use deadlines::{Deadlines,DeadlineError};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskId(pub u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueError { Full, Duplicate }

pub struct RunQueue<const N: usize> {
    tasks: [Option<TaskId>; N],
    cursor: usize,
}

impl<const N: usize> Default for RunQueue<N> {
    fn default() -> Self { Self::new() }
}
impl<const N: usize> RunQueue<N> {
    pub const fn new() -> Self { Self { tasks: [None; N], cursor: 0 } }
    pub fn add(&mut self, id: TaskId) -> Result<(), QueueError> {
        if self.tasks.contains(&Some(id)) { return Err(QueueError::Duplicate); }
        let slot = self.tasks.iter_mut().find(|s| s.is_none()).ok_or(QueueError::Full)?;
        *slot = Some(id);
        Ok(())
    }
    pub fn remove(&mut self, id: TaskId) -> bool {
        if let Some(slot) = self.tasks.iter_mut().find(|s| **s == Some(id)) {
            *slot = None;
            true
        } else { false }
    }
    pub fn next_task(&mut self) -> Option<TaskId> {
        for _ in 0..N {
            let i = self.cursor;
            self.cursor = (i + 1) % N;
            if let Some(id) = self.tasks[i] { return Some(id); }
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_robin_and_remove() {
        let mut q = RunQueue::<2>::new();
        assert_eq!(q.next_task(), None);
        q.add(TaskId(1)).unwrap();
        q.add(TaskId(2)).unwrap();
        assert_eq!(q.add(TaskId(1)), Err(QueueError::Duplicate));
        assert_eq!(q.next_task(), Some(TaskId(1)));
        assert_eq!(q.next_task(), Some(TaskId(2)));
        assert!(q.remove(TaskId(1)));
        assert_eq!(q.next_task(), Some(TaskId(2)));
    }
}
