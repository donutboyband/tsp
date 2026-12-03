//! Runtime values of the native engine.
//!
//! Values have P's semantics: assignment copies, and collections update in place. Sharing
//! is copy-on-write through `Rc`, so a copy is cheap until one side changes.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

pub use super::slots::{SlotMap, SlotSet};

#[derive(Debug, Clone)]
pub enum Value {
    /// `null`, the default machine reference.
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Rc<str>),
    /// An enum member: enum index, member index.
    Enum(u32, u32),
    /// A machine, by id.
    Machine(u32),
    /// A named tuple's fields, in type order.
    Tuple(Rc<Vec<Value>>),
    Seq(Rc<Vec<Value>>),
    /// A set, in P's enumeration order (see [`SlotSet`]).
    Set(Rc<SlotSet>),
    /// A map, in P's enumeration order (see [`SlotMap`]).
    Map(Rc<SlotMap>),
}

impl Value {
    fn rank(&self) -> u8 {
        match self {
            Value::Null => 0,
            Value::Bool(_) => 1,
            Value::Int(_) => 2,
            Value::Float(_) => 3,
            Value::Str(_) => 4,
            Value::Enum(..) => 5,
            Value::Machine(_) => 6,
            Value::Tuple(_) => 7,
            Value::Seq(_) => 8,
            Value::Set(_) => 9,
            Value::Map(_) => 10,
        }
    }

    pub fn as_bool(&self) -> bool {
        matches!(self, Value::Bool(true))
    }
}

impl Ord for Value {
    fn cmp(&self, other: &Self) -> Ordering {
        use Value::*;
        match (self, other) {
            (Null, Null) => Ordering::Equal,
            (Bool(a), Bool(b)) => a.cmp(b),
            (Int(a), Int(b)) => a.cmp(b),
            // A total order, so floats can be set elements and map keys; `-0.0` and `0.0`
            // are the same key, as in Snap Pea. Comparisons in the model use IEEE rules
            // instead (`compile::compare`).
            (Float(a), Float(b)) => (a + 0.0).total_cmp(&(b + 0.0)),
            (Str(a), Str(b)) => a.cmp(b),
            (Enum(a, x), Enum(b, y)) => (a, x).cmp(&(b, y)),
            (Machine(a), Machine(b)) => a.cmp(b),
            (Tuple(a), Tuple(b)) | (Seq(a), Seq(b)) => {
                if Rc::ptr_eq(a, b) {
                    Ordering::Equal
                } else {
                    a.cmp(b)
                }
            }
            (Set(a), Set(b)) => {
                if Rc::ptr_eq(a, b) {
                    Ordering::Equal
                } else {
                    a.cmp(b)
                }
            }
            (Map(a), Map(b)) => {
                if Rc::ptr_eq(a, b) {
                    Ordering::Equal
                } else {
                    a.cmp(b)
                }
            }
            (a, b) => a.rank().cmp(&b.rank()),
        }
    }
}

impl PartialOrd for Value {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            // Without sorting, as ordering them would.
            (Value::Set(a), Value::Set(b)) => Rc::ptr_eq(a, b) || a == b,
            (Value::Map(a), Value::Map(b)) => Rc::ptr_eq(a, b) || a == b,
            _ => self.cmp(other) == Ordering::Equal,
        }
    }
}

impl Eq for Value {}

/// Agrees with equality: `-0.0` hashes as `0.0`, and sets and maps whatever their order.
impl Hash for Value {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u8(self.rank());
        match self {
            Value::Null => {}
            Value::Bool(b) => state.write_u8(*b as u8),
            Value::Int(i) => state.write_i64(*i),
            Value::Float(f) => state.write_u64((f + 0.0).to_bits()),
            Value::Str(s) => s.hash(state),
            Value::Enum(a, b) => {
                state.write_u32(*a);
                state.write_u32(*b);
            }
            Value::Machine(m) => state.write_u32(*m),
            Value::Tuple(t) | Value::Seq(t) => {
                state.write_usize(t.len());
                for x in t.iter() {
                    x.hash(state);
                }
            }
            Value::Set(s) => s.hash(state),
            Value::Map(m) => m.hash(state),
        }
    }
}

/// A float as P prints it (C#'s shortest round-trip `double.ToString()`).
pub fn format_double(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if f == 0.0 {
        return if f.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    let sci = format!("{:e}", f.abs());
    let (mant, exp) = sci.split_once('e').expect("exponent");
    let exp: i32 = exp.parse().expect("exponent digits");
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let neg = if f < 0.0 { "-" } else { "" };
    if !(-4..15).contains(&exp) {
        let mut m = String::new();
        m.push_str(&digits[..1]);
        if digits.len() > 1 {
            m.push('.');
            m.push_str(&digits[1..]);
        }
        let sign = if exp < 0 { '-' } else { '+' };
        return format!("{neg}{m}E{sign}{:02}", exp.abs());
    }
    let mut out = String::from(neg);
    if exp >= 0 {
        let int_len = exp as usize + 1;
        if digits.len() <= int_len {
            out.push_str(digits);
            for _ in digits.len()..int_len {
                out.push('0');
            }
        } else {
            out.push_str(&digits[..int_len]);
            out.push('.');
            out.push_str(&digits[int_len..]);
        }
    } else {
        out.push_str("0.");
        for _ in 0..(-exp - 1) {
            out.push('0');
        }
        out.push_str(digits);
    }
    out
}

/// Writes `v` as P's `format` does. `machine` names a machine id.
pub fn display(v: &Value, out: &mut String, machine: &dyn Fn(u32) -> String) {
    match v {
        Value::Null => {}
        Value::Bool(b) => out.push_str(if *b { "True" } else { "False" }),
        Value::Int(i) => out.push_str(&i.to_string()),
        Value::Float(f) => out.push_str(&format_double(*f)),
        Value::Str(s) => out.push_str(s),
        // P prints enum values as integers; tsp names them explicitly (`EnumName`).
        Value::Enum(_, i) => out.push_str(&i.to_string()),
        Value::Machine(id) => out.push_str(&machine(*id)),
        Value::Tuple(t) => {
            out.push('<');
            for x in t.iter() {
                display(x, out, machine);
                out.push(',');
            }
            out.push('>');
        }
        Value::Seq(s) => {
            out.push('(');
            for (i, x) in s.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                display(x, out, machine);
            }
            out.push(')');
        }
        Value::Set(s) => {
            let mut items: Vec<String> = s
                .iter()
                .map(|x| {
                    let mut t = String::new();
                    display(x, &mut t, machine);
                    t
                })
                .collect();
            items.sort();
            out.push('(');
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push('<');
                out.push_str(x);
                out.push('>');
            }
            out.push(')');
        }
        Value::Map(m) => {
            let mut items: Vec<(String, &Value)> = m
                .iter()
                .map(|(k, x)| {
                    let mut t = String::new();
                    display(k, &mut t, machine);
                    (t, x)
                })
                .collect();
            items.sort_by(|a, b| a.0.cmp(&b.0));
            out.push('(');
            for (i, (k, x)) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push('<');
                out.push_str(k);
                out.push_str("->");
                display(x, out, machine);
                out.push('>');
            }
            out.push(')');
        }
    }
}
