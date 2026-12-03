//! Regressions from independent review (2026-10-05).

use std::str::FromStr;

use bigdecimal::BigDecimal;
use memrail_dsl::binding::{BindingRule, Glob, Mode};
use memrail_dsl::time::Timestamp;
use memrail_dsl::value::{DecSpecial, Value};
use memrail_dsl::{compile, Context, Event, Version};

fn now() -> Timestamp {
    Timestamp::parse_iso("2026-10-05T12:00:00Z").unwrap()
}

fn ctx_with_event() -> Context {
    let mut c = Context { current_time: Some(now()), project_id: Some(Value::str("p")), ..Default::default() };
    c.events.push(Event {
        project_id: Some(Value::str("p")),
        event_id: Some(Value::str("e1")),
        ..Event::simple("user", "clicked", "button", now())
    });
    c
}

#[test]
fn glob_classes_with_brackets_match_like_fnmatch() {
    assert!(Glob::new("[![]*").matches("user"));
    assert!(!Glob::new("[![]*").matches("[x"));
    assert!(Glob::new("[[]x").matches("[x"));
    // The identity rule from the review must apply: subject must be bound.
    let mut c = ctx_with_event();
    c.rules.push(BindingRule {
        project: None,
        subject: Some(Glob::new("[![]*")),
        verb: None,
        object: None,
        defaults_subject: Mode::Same,
        defaults_object: Mode::Any,
        priority: 1,
    });
    let t = compile("event.user.clicked.button IN 'PT1H'", Version::V2).unwrap();
    assert!(!t.evaluate(&c).unwrap().value);
}

#[test]
fn durations_never_wrap() {
    let c = ctx_with_event();
    let t = compile("event.user.clicked.button IN 'PT5316911983139663491615228241121378304S'", Version::V2).unwrap();
    assert_eq!(t.evaluate(&c).unwrap_err().class, "OverflowError");
    for d in ["PT340282366920938463463374607431769S", "P170141183460469231731687303715884105727Y", "P1000000000D"] {
        assert!(compile(&format!("event.a.b.c IN '{}'", d), Version::V3).is_err(), "{}", d);
    }
}

#[test]
fn decimal_nan_and_infinity_follow_python() {
    let mut c = Context::default();
    c.state.insert("a.b".into(), Value::DecimalSpecial(DecSpecial::NaN { negative: false, signaling: false, payload: String::new() }));
    let t = compile("NOT state.a.b > 1000000000000000.0", Version::V2).unwrap();
    assert_eq!(t.evaluate(&c).unwrap_err().class, "InvalidOperation");
    assert!(!compile("state.a.b == 1", Version::V2).unwrap().evaluate(&c).unwrap().value);

    c.state.insert("a.b".into(), Value::DecimalSpecial(DecSpecial::Inf { negative: false }));
    assert!(compile("state.a.b + 1000000000000000.0 > 0", Version::V2).unwrap().evaluate(&c).unwrap().value);
    c.state.insert("a.c".into(), Value::Decimal(BigDecimal::from_str("0").unwrap()));
    assert_eq!(
        compile("state.a.b * state.a.c > 0", Version::V2).unwrap().evaluate(&c).unwrap_err().class,
        "InvalidOperation"
    );
}

#[test]
fn runtime_errors_keep_partial_matches() {
    let mut c = ctx_with_event();
    c.state.insert("user.age".into(), Value::int(5));
    let t = compile("event.user.clicked.button IN 'PT1H' AND state.user.age > 'bad'", Version::V2).unwrap();
    let err = t.evaluate(&c).unwrap_err();
    assert_eq!(err.class, "DSLValidationError");
    assert_eq!(err.matched_events, vec![0]);
}

#[test]
fn regex_memory_is_bounded() {
    let nine = ["state.user.name MATCHES 'a'"; 9].join(" AND ");
    assert!(compile(&nine, Version::V3).is_err());
    assert!(compile(&["state.user.name MATCHES 'a'"; 8].join(" AND "), Version::V3).is_ok());
    assert!(compile("state.user.name MATCHES '[a-z]{10000}'", Version::V3).is_err());
}

/// `int / int` and `Decimal / Decimal` round once, exactly as CPython does
/// (fixture generated with Python 3.11, including exact and near ties).
#[test]
fn division_rounds_once_like_cpython() {
    use bigdecimal::BigDecimal;
    use memrail_dsl::value::{decimal_div_round, py_arith, py_float_repr};
    use num_bigint::BigInt;
    use std::str::FromStr;
    let data = include_str!("data/division.jsonl");
    let mut checked = 0;
    for line in data.lines() {
        let c: serde_json::Value = serde_json::from_str(line).unwrap();
        let (x, y, want) = (c["x"].as_str().unwrap(), c["y"].as_str().unwrap(), c["want"].as_str().unwrap());
        if c["kind"] == "int" {
            let got = py_arith('/', &Value::Int(BigInt::from_str(x).unwrap()), &Value::Int(BigInt::from_str(y).unwrap()));
            let got = match got {
                Ok(Value::Float(f)) => py_float_repr(f),
                Err((class, _)) => class.to_string(),
                other => panic!("{:?}", other),
            };
            assert_eq!(got, want, "{} / {}", x, y);
        } else {
            let prec = c["prec"].as_u64().unwrap();
            let got = decimal_div_round(&BigDecimal::from_str(x).unwrap(), &BigDecimal::from_str(y).unwrap(), prec);
            assert_eq!(got, BigDecimal::from_str(want).unwrap(), "{} / {} at {}", x, y, prec);
            // Exactly `prec` digits unless the quotient is exact.
            assert!(got.digits() <= prec, "{} / {}", x, y);
        }
        checked += 1;
    }
    assert!(checked > 3000);
}

/// `repr(float)` matches CPython, including ties between two shortest
/// candidates (fixture generated with Python 3.11; values as hex floats).
#[test]
fn float_repr_matches_cpython() {
    use memrail_dsl::value::py_float_repr;
    fn from_hex(h: &str) -> f64 {
        // Python float.hex(): [-]0x1.<hex>p<exp> or 0x0.<hex>p-1022
        let (neg, h) = match h.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, h),
        };
        let h = h.strip_prefix("0x").unwrap();
        let (mant, exp) = h.split_once('p').unwrap();
        let (int, frac) = mant.split_once('.').unwrap_or((mant, "0"));
        let frac_bits = u64::from_str_radix(&format!("{:0<13}", frac), 16).unwrap();
        let exp: i32 = exp.parse().unwrap();
        let bits = if int == "0" {
            frac_bits
        } else {
            (((exp + 1023) as u64) << 52) | frac_bits
        };
        let f = f64::from_bits(bits);
        if neg { -f } else { f }
    }
    let mut n = 0;
    for line in include_str!("data/float_repr.jsonl").lines() {
        let pair: (String, String) = serde_json::from_str(line).unwrap();
        let f = from_hex(&pair.0);
        assert_eq!(py_float_repr(f), pair.1, "{}", pair.0);
        n += 1;
    }
    assert!(n > 10000);
}

/// The v2 division guard is `right == 0`, which raises InvalidOperation for
/// a signaling NaN before the division (found by the differential fuzzer on
/// Linux: `'1.5e3' / sNaN` coerces to float / Decimal).
#[test]
fn division_guard_signals_on_snan() {
    use memrail_dsl::value::DecSpecial;
    let mut c = Context { current_time: Some(now()), ..Default::default() };
    c.state.insert(
        "c.d".into(),
        Value::DecimalSpecial(DecSpecial::NaN { negative: true, signaling: true, payload: "7".into() }),
    );
    c.state.insert("x.y".into(), Value::int(1));
    let t = compile("state.x.y == '1.5e3' / state.c.d", Version::V2).unwrap();
    assert_eq!(t.evaluate(&c).unwrap_err().class, "InvalidOperation");
    // A quiet NaN passes the guard and fails the division with TypeError.
    c.state.insert("c.d".into(), Value::DecimalSpecial(DecSpecial::NaN { negative: false, signaling: false, payload: String::new() }));
    assert_eq!(t.evaluate(&c).unwrap_err().class, "TypeError");
}
