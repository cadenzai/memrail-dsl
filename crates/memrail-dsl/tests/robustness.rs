//! Random token soup must never panic: parsers return errors and evaluation
//! is total (v3) or returns a v2 runtime error.

use memrail_dsl::time::Timestamp;
use memrail_dsl::value::Value;
use memrail_dsl::{compile, Context, Event, Version};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick<'a>(&mut self, xs: &'a [&'a str]) -> &'a str {
        xs[(self.next() % xs.len() as u64) as usize]
    }
}

const TOKENS: &[&str] = &[
    "state.user.tier", "state.order.total", "tag.intent", "event.user.clicked.button", "event.p.user.clicked.button",
    "COUNT", "WHERE", "IN", "EXISTS", "AND", "OR", "NOT", "MATCHES", "STARTS_WITH", "CONTAINS", "==", "!=", "<", ">=",
    "=", "+", "-", "*", "/", "(", ")", "[", "]", ",", "'gold'", "'PT1H'", "'P0D'", "'{{user.id}}'", "5", "0.1", "-3",
    "true", "false", "state(", "recent_event(", "{", "}", ":", "'(a'", "'^\\d+$'", "\u{0665}", "x", "'", "\\", "bind(",
    "subject='same'", "k", "1.", "event.", "state.", "tag.",
];

fn ctx() -> Context {
    let mut c = Context::default();
    c.state.insert("user.tier".into(), Value::str("gold"));
    c.state.insert("order.total".into(), Value::int(5));
    c.state.insert("user.id".into(), Value::str("u1"));
    c.tags.insert("intent".into(), Value::str("billing"));
    let now = Timestamp::parse_iso("2026-10-05T12:00:00Z").unwrap();
    c.current_time = Some(now);
    c.fallback_now = Some(now);
    c.project_id = Some(Value::str("p"));
    c.events.push(Event { project_id: Some(Value::str("p")), ..Event::simple("user", "clicked", "button", now) });
    c
}

#[test]
fn random_token_soup_never_panics() {
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let c = ctx();
    let mut accepted = [0usize; 2];
    for _ in 0..40_000 {
        let n = 1 + (rng.next() % 12) as usize;
        let src: Vec<&str> = (0..n).map(|_| rng.pick(TOKENS)).collect();
        let src = src.join(" ");
        for (i, v) in [Version::V2, Version::V3].into_iter().enumerate() {
            if let Ok(t) = compile(&src, v) {
                accepted[i] += 1;
                let r = t.evaluate(&c);
                if v == Version::V3 {
                    assert!(r.is_ok(), "v3 evaluation must be total: {:?} -> {:?}", src, r);
                }
                let _ = t.dependencies();
            }
        }
    }
    assert!(accepted[0] > 100 && accepted[1] > 100, "generator too weak: {:?}", accepted);
}

#[test]
fn hostile_sizes_are_rejected_not_crashed() {
    let deep = |n: usize| format!("{}state.a.b == 1{}", "(".repeat(n), ")".repeat(n));
    let chain = |n: usize| vec!["state.a.b == 1"; n].join(" AND ");
    for v in [Version::V2, Version::V3] {
        assert!(compile(&deep(50), v).is_ok());
        assert!(compile(&deep(10_000), v).is_err());
        assert!(compile(&chain(400), v).is_ok());
        assert!(compile(&chain(20_000), v).is_err());
        assert!(compile(&"x".repeat(70_000), v).is_err());
    }
    assert!(compile(&format!("{}state.a.b", "NOT ".repeat(30_000)), Version::V3).is_err());
    assert!(compile(&format!("state.a.b == {}1", "-".repeat(30_000)), Version::V3).is_err());
    let arith = format!("state.a.b == {}", vec!["1"; 20_000].join(" + "));
    assert!(compile(&arith, Version::V2).is_err());
    assert!(compile(&arith, Version::V3).is_err());
}

/// Hostile plain-JSON contexts (as the WebAssembly API receives them) are
/// rejected or evaluated, never a panic: multi-byte text in timestamps and
/// numbers, wrong types, and odd shapes.
#[test]
fn hostile_plain_contexts_never_panic() {
    use memrail_dsl::json::plain_context;
    const TEXT: &[&str] = &[
        "😀😀😀", "2026-10-0😀T12:00:00Z", "2026-10-05T12:00:00😀", "2026-10-05T😀", "é", "", " ", "2026-10-05",
        "2026-10-05T12:00:00.😀Z", "2026-10-05T12:00:00+😀", "9999-12-31T23:59:59.999999Z", "0000-00-00",
        "2026-10-05T12:00:00Z", "١٢٣", "NaN", "-sNaN42", "1e309", "\u{0}", "\u{1c}5",
    ];
    let mut rng = Rng(0xD1B54A32D192ED03);
    let triggers = [
        compile("state.a.b == 1 AND event.a.b.c IN 'PT1H'", Version::V2).unwrap(),
        compile("state.a.b == 1 AND event.a.b.c IN 'PT1H'", Version::V3).unwrap(),
    ];
    for _ in 0..20_000 {
        let t = |rng: &mut Rng| serde_json::Value::String(rng.pick(TEXT).to_string());
        let any = |rng: &mut Rng| match rng.next() % 6 {
            0 => serde_json::json!(1),
            1 => serde_json::json!({"$decimal": rng.pick(TEXT)}),
            2 => serde_json::json!([rng.pick(TEXT)]),
            3 => serde_json::json!(null),
            4 => serde_json::json!({"x": 1}),
            _ => serde_json::Value::String(rng.pick(TEXT).to_string()),
        };
        let j = serde_json::json!({
            "state": {"a.b": any(&mut rng)},
            "tags": {"intent": any(&mut rng)},
            "now": t(&mut rng),
            "events": [{"subject": "a", "verb": "b", "object": "c", "ts": t(&mut rng),
                        "attributes": {"k": any(&mut rng)}, "event_id": any(&mut rng)}],
        });
        if let Ok(ctx) = plain_context(&j) {
            for trig in &triggers {
                let _ = trig.evaluate(&ctx);
            }
        }
    }
}
