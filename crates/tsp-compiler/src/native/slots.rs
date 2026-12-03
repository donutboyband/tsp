//! Sets and maps that enumerate in the order P's do.
//!
//! P runs on .NET, whose `HashSet<T>` and `Dictionary<K, V>` keep their entries in an
//! array of slots: a new entry takes the most recently freed slot, or else the next one
//! at the end, and enumeration walks the slots in order. So iteration order depends on
//! the order of inserts and removes, not on the values, and a loop over a set, or a
//! `choose` from one, sees the elements in that order. Snap Pea copies the scheme
//! (`SlotSet`, `SlotMap`), and so do these, so a native schedule runs the same as on
//! Snap Pea. Equality, ordering and hashing ignore the order.
//!
//! Lookups scan the slots while there are at most [`SCAN`] of them, as most model
//! collections are small; past that a hash index from key to slot is kept too.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};

use super::value::Value;

/// Collections with at most this many slots (live or freed) are searched by scanning.
const SCAN: usize = 8;

/// A fast multiplicative hasher: keys are small, and nothing here is attacker-chosen, so
/// SipHash's protection isn't needed.
#[derive(Default)]
pub(super) struct Fx(u64);

impl Hasher for Fx {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    fn write_u8(&mut self, n: u8) {
        self.write_u64(n as u64);
    }
    fn write_u32(&mut self, n: u32) {
        self.write_u64(n as u64);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
    fn write_i64(&mut self, n: i64) {
        self.write_u64(n as u64);
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

pub(super) type FxBuild = BuildHasherDefault<Fx>;

/// The hash of one value on its own, for order-independent sums.
pub(super) fn hash_one(v: &Value) -> u64 {
    let mut h = Fx::default();
    v.hash(&mut h);
    h.finish()
}

/// An entry's key: a set's element, a map's key.
trait Keyed: Clone {
    fn key(&self) -> &Value;
}

impl Keyed for Value {
    fn key(&self) -> &Value {
        self
    }
}

impl Keyed for (Value, Value) {
    fn key(&self) -> &Value {
        &self.0
    }
}

/// Slots, a free list and, past [`SCAN`] slots, an index.
#[derive(Debug, Clone)]
struct Slots<T> {
    slots: Vec<Option<T>>,
    free: Vec<u32>,
    len: usize,
    index: Option<HashMap<Value, u32, FxBuild>>,
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Slots {
            slots: Vec::new(),
            free: Vec::new(),
            len: 0,
            index: None,
        }
    }
}

impl<T: Keyed> Slots<T> {
    #[inline]
    fn find(&self, k: &Value) -> Option<usize> {
        match &self.index {
            Some(ix) => ix.get(k).map(|&s| s as usize),
            None => self
                .slots
                .iter()
                .position(|s| s.as_ref().is_some_and(|e| key_eq(e.key(), k))),
        }
    }

    /// Puts `e`, whose key is new, in a slot; returns the slot.
    fn push(&mut self, e: T) -> usize {
        let key = self.index.is_some().then(|| e.key().clone());
        let slot = match self.free.pop() {
            Some(s) => {
                self.slots[s as usize] = Some(e);
                s as usize
            }
            None => {
                self.slots.push(Some(e));
                self.slots.len() - 1
            }
        };
        self.len += 1;
        match (&mut self.index, key) {
            (Some(ix), Some(k)) => {
                ix.insert(k, slot as u32);
            }
            _ if self.slots.len() > SCAN => {
                let mut ix = HashMap::with_capacity_and_hasher(self.len * 2, FxBuild::default());
                for (i, s) in self.slots.iter().enumerate() {
                    if let Some(e) = s {
                        ix.insert(e.key().clone(), i as u32);
                    }
                }
                self.index = Some(ix);
            }
            _ => {}
        }
        slot
    }

    fn take(&mut self, k: &Value) -> Option<T> {
        let slot = match &mut self.index {
            Some(ix) => ix.remove(k)? as usize,
            None => self.find(k)?,
        };
        self.free.push(slot as u32);
        self.len -= 1;
        self.slots[slot].take()
    }

    fn iter(&self) -> Occupied<'_, T> {
        Occupied {
            slots: self.slots.iter(),
            remaining: self.len,
        }
    }
}

/// `a == b`, with the common key types compared inline.
#[inline(always)]
fn key_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Machine(x), Value::Machine(y)) => x == y,
        _ => a == b,
    }
}

/// The occupied slots, in slot order.
pub struct Occupied<'a, T> {
    slots: std::slice::Iter<'a, Option<T>>,
    remaining: usize,
}

impl<'a, T> Iterator for Occupied<'a, T> {
    type Item = &'a T;

    #[inline]
    fn next(&mut self) -> Option<&'a T> {
        let item = self.slots.find_map(|s| s.as_ref())?;
        self.remaining -= 1;
        Some(item)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<T> ExactSizeIterator for Occupied<'_, T> {}

/// A set with .NET `HashSet<T>` enumeration order.
#[derive(Debug, Clone, Default)]
pub struct SlotSet(Slots<Value>);

impl SlotSet {
    pub fn len(&self) -> usize {
        self.0.len
    }

    pub fn is_empty(&self) -> bool {
        self.0.len == 0
    }

    pub fn contains(&self, v: &Value) -> bool {
        self.0.find(v).is_some()
    }

    /// Adds `v`; false if it was there already.
    pub fn insert(&mut self, v: Value) -> bool {
        if self.contains(&v) {
            return false;
        }
        self.0.push(v);
        true
    }

    pub fn remove(&mut self, v: &Value) -> bool {
        self.0.take(v).is_some()
    }

    pub fn iter(&self) -> Occupied<'_, Value> {
        self.0.iter()
    }
}

/// A map with .NET `Dictionary<K, V>` enumeration order.
#[derive(Debug, Clone, Default)]
pub struct SlotMap(Slots<(Value, Value)>);

impl SlotMap {
    pub fn len(&self) -> usize {
        self.0.len
    }

    pub fn is_empty(&self) -> bool {
        self.0.len == 0
    }

    pub fn contains_key(&self, k: &Value) -> bool {
        self.0.find(k).is_some()
    }

    pub fn get(&self, k: &Value) -> Option<&Value> {
        let s = self.0.find(k)?;
        self.0.slots[s].as_ref().map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, k: &Value) -> Option<&mut Value> {
        let s = self.0.find(k)?;
        self.0.slots[s].as_mut().map(|(_, v)| v)
    }

    /// `m[k] = v`: in place if `k` is there, else in a new slot.
    pub fn insert(&mut self, k: Value, v: Value) {
        match self.get_mut(&k) {
            Some(x) => *x = v,
            None => {
                self.0.push((k, v));
            }
        }
    }

    /// The value at `k`, added as `null` first if `k` is new.
    pub fn get_or_null(&mut self, k: Value) -> &mut Value {
        let s = match self.0.find(&k) {
            Some(s) => s,
            None => self.0.push((k, Value::Null)),
        };
        &mut self.0.slots[s].as_mut().expect("an occupied slot").1
    }

    pub fn remove(&mut self, k: &Value) -> bool {
        self.0.take(k).is_some()
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&Value, &Value)> {
        self.0.iter().map(|(k, v)| (k, v))
    }

    pub fn keys(&self) -> impl ExactSizeIterator<Item = &Value> {
        self.0.iter().map(|(k, _)| k)
    }

    pub fn values(&self) -> impl ExactSizeIterator<Item = &Value> {
        self.0.iter().map(|(_, v)| v)
    }
}

// Equality, ordering and hashing ignore the slot order.

impl PartialEq for SlotSet {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().all(|x| other.contains(x))
    }
}

impl Eq for SlotSet {}

impl Ord for SlotSet {
    fn cmp(&self, other: &Self) -> Ordering {
        if self == other {
            return Ordering::Equal;
        }
        let mut a: Vec<&Value> = self.iter().collect();
        let mut b: Vec<&Value> = other.iter().collect();
        a.sort();
        b.sort();
        a.cmp(&b)
    }
}

impl PartialOrd for SlotSet {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Hash for SlotSet {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let sum = self.iter().fold(0u64, |h, x| h.wrapping_add(hash_one(x)));
        state.write_u64(sum);
    }
}

impl PartialEq for SlotMap {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().all(|(k, v)| other.get(k) == Some(v))
    }
}

impl Eq for SlotMap {}

impl Ord for SlotMap {
    fn cmp(&self, other: &Self) -> Ordering {
        if self == other {
            return Ordering::Equal;
        }
        let mut a: Vec<(&Value, &Value)> = self.iter().collect();
        let mut b: Vec<(&Value, &Value)> = other.iter().collect();
        a.sort();
        b.sort();
        a.cmp(&b)
    }
}

impl PartialOrd for SlotMap {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Hash for SlotMap {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let sum = self.iter().fold(0u64, |h, (k, v)| {
            h.wrapping_add(hash_one(k).wrapping_mul(31).wrapping_add(hash_one(v)))
        });
        state.write_u64(sum);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ints(s: &SlotSet) -> Vec<i64> {
        s.iter()
            .map(|v| match v {
                Value::Int(i) => *i,
                _ => unreachable!(),
            })
            .collect()
    }

    /// The order Snap Pea's `slot_order` test checks, and the same past the scan size.
    #[test]
    fn slot_order() {
        for n in [4, 20] {
            let mut s = SlotSet::default();
            for i in 0..n {
                s.insert(Value::Int(i));
            }
            s.remove(&Value::Int(1));
            s.remove(&Value::Int(2));
            s.insert(Value::Int(99));
            let mut want: Vec<i64> = vec![0, 99];
            want.extend(3..n);
            assert_eq!(ints(&s), want);
            assert!(s.contains(&Value::Int(99)) && !s.contains(&Value::Int(1)));
        }
    }

    #[test]
    fn equal_whatever_the_order() {
        let mut a = SlotSet::default();
        let mut b = SlotSet::default();
        for i in 0..12 {
            a.insert(Value::Int(i));
            b.insert(Value::Int(11 - i));
        }
        assert_eq!(a, b);
        assert_eq!(
            hash_one(&Value::Set(a.into())),
            hash_one(&Value::Set(b.into()))
        );
        let mut m = SlotMap::default();
        m.insert(Value::Int(1), Value::Int(10));
        m.insert(Value::Int(2), Value::Int(20));
        m.insert(Value::Int(1), Value::Int(11));
        assert_eq!(m.keys().len(), 2);
        assert_eq!(m.get(&Value::Int(1)), Some(&Value::Int(11)));
    }
}
