//! Median age buffer — maintains a sliding window of clock offset samples
//! and returns the lower median for robust clock drift estimation.

use std::collections::VecDeque;

pub struct MedianAgeBuffer {
    samples: VecDeque<i64>,
    capacity: usize,
}

impl MedianAgeBuffer {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0, "MedianAgeBuffer capacity must be > 0");
        Self {
            samples: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    pub fn add(&mut self, value: i64) {
        if self.samples.len() >= self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(value);
    }

    pub fn median(&self) -> i64 {
        let len = self.samples.len();
        if len == 0 {
            return 0;
        }
        let mut sorted: Vec<i64> = self.samples.iter().copied().collect();
        sorted.sort_unstable();
        if len % 2 == 1 {
            sorted[len / 2]
        } else {
            sorted[len / 2 - 1]
        }
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_buffer_is_empty() {
        let buf = MedianAgeBuffer::new(5);
        assert_eq!(buf.len(), 0);
        assert!(buf.is_empty());
        assert_eq!(buf.median(), 0);
    }

    #[test]
    fn single_element_median() {
        let mut buf = MedianAgeBuffer::new(5);
        buf.add(42);
        assert_eq!(buf.len(), 1);
        assert!(!buf.is_empty());
        assert_eq!(buf.median(), 42);
    }

    #[test]
    fn odd_count_median() {
        let mut buf = MedianAgeBuffer::new(5);
        for &v in &[1, 3, 5, 2, 4] {
            buf.add(v);
        }
        // sorted: [1, 2, 3, 4, 5], middle index = 2 → 3
        assert_eq!(buf.len(), 5);
        assert_eq!(buf.median(), 3);
    }

    #[test]
    fn even_count_lower_median() {
        let mut buf = MedianAgeBuffer::new(5);
        for &v in &[10, 50, 30, 20] {
            buf.add(v);
        }
        // sorted: [10, 20, 30, 50], lower median index = len/2 - 1 = 1 → 20
        assert_eq!(buf.len(), 4);
        assert_eq!(buf.median(), 20);
    }

    #[test]
    fn fifo_eviction_when_full() {
        let mut buf = MedianAgeBuffer::new(3);
        buf.add(1);
        buf.add(2);
        buf.add(3);
        assert_eq!(buf.len(), 3);
        // buffer full, adding 4 evicts 1
        buf.add(4);
        assert_eq!(buf.len(), 3);
        // remaining values: [2, 3, 4], sorted median index = 1 → 3
        assert_eq!(buf.median(), 3);
    }

    #[test]
    fn clear_resets_buffer() {
        let mut buf = MedianAgeBuffer::new(5);
        buf.add(10);
        buf.add(20);
        buf.add(30);
        assert_eq!(buf.len(), 3);
        buf.clear();
        assert_eq!(buf.len(), 0);
        assert!(buf.is_empty());
        assert_eq!(buf.median(), 0);
    }

    #[test]
    fn negative_values_median() {
        let mut buf = MedianAgeBuffer::new(5);
        buf.add(-5);
        buf.add(-10);
        buf.add(-3);
        // sorted: [-10, -5, -3], median index = 1 → -5
        assert_eq!(buf.len(), 3);
        assert_eq!(buf.median(), -5);
    }

    #[test]
    #[should_panic]
    fn new_with_zero_capacity_panics() {
        let _ = MedianAgeBuffer::new(0);
    }

    #[test]
    fn large_capacity_large_input() {
        let mut buf = MedianAgeBuffer::new(1000);
        for i in 0..1000 {
            buf.add(i);
        }
        assert_eq!(buf.len(), 1000);
        // sorted 0..999, lower median index = 1000/2 - 1 = 499
        assert_eq!(buf.median(), 499);
    }

    #[test]
    fn extreme_mixed_values_median() {
        // i64::MIN 和 i64::MAX 混合排序应正确
        let mut buf = MedianAgeBuffer::new(5);
        buf.add(i64::MAX);
        buf.add(i64::MIN);
        buf.add(0);
        buf.add(100);
        buf.add(-100);
        // 排序: i64::MIN, -100, 0, 100, i64::MAX → median = 0
        assert_eq!(buf.median(), 0);
    }

    #[test]
    fn all_same_values_median() {
        let mut buf = MedianAgeBuffer::new(5);
        for _ in 0..5 {
            buf.add(42);
        }
        assert_eq!(buf.median(), 42);
    }
}
