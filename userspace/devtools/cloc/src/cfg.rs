//! Three-valued evaluation of cfg predicates, matching cloc_akuma's two worlds.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    Str(String),
    Open,
    Close,
    Comma,
    Eq,
}
#[derive(Debug)]
enum Expr {
    Atom(String, Option<String>),
    Call(String, Vec<Expr>),
}
fn tokens(s: &str) -> Vec<Token> {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() {
        match c[i] {
            '(' => out.push(Token::Open),
            ')' => out.push(Token::Close),
            ',' => out.push(Token::Comma),
            '=' => out.push(Token::Eq),
            '"' => {
                i += 1;
                let mut v = String::new();
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' && i + 1 < c.len() {
                        v.push(c[i]);
                        i += 1;
                    }
                    v.push(c[i]);
                    i += 1;
                }
                out.push(Token::Str(v));
            }
            ch if ch.is_alphanumeric() || ch == '_' || ch == '-' => {
                let start = i;
                while i + 1 < c.len()
                    && (c[i + 1].is_alphanumeric() || c[i + 1] == '_' || c[i + 1] == '-')
                {
                    i += 1;
                }
                out.push(Token::Word(c[start..=i].iter().collect()));
            }
            _ => {}
        }
        i += 1;
    }
    out
}
fn parse(t: &[Token], i: &mut usize) -> Expr {
    let name = match t.get(*i) {
        Some(Token::Word(s)) | Some(Token::Str(s)) => s.clone(),
        _ => {
            *i += 1;
            return Expr::Atom("?".into(), None);
        }
    };
    *i += 1;
    if t.get(*i) == Some(&Token::Open) {
        *i += 1;
        let mut children = Vec::new();
        while *i < t.len() && t[*i] != Token::Close {
            if t[*i] == Token::Comma {
                *i += 1;
            } else {
                children.push(parse(t, i));
            }
        }
        *i += 1;
        Expr::Call(name.to_lowercase(), children)
    } else if t.get(*i) == Some(&Token::Eq) {
        *i += 1;
        let value = match t.get(*i) {
            Some(Token::Word(s)) | Some(Token::Str(s)) => s.clone(),
            _ => String::new(),
        };
        *i += 1;
        Expr::Atom(name, Some(value))
    } else {
        Expr::Atom(name, None)
    }
}
fn eval(e: &Expr, tests: bool, kernel_gate: bool) -> Option<bool> {
    match e {
        Expr::Atom(n, v) if n == "test" && v.is_none() => Some(tests),
        Expr::Atom(n, Some(v)) if n == "feature" && v == "no-tests" && kernel_gate => Some(!tests),
        Expr::Atom(..) => None,
        Expr::Call(n, children) => {
            let values: Vec<_> = children
                .iter()
                .map(|c| eval(c, tests, kernel_gate))
                .collect();
            match n.as_str() {
                "all" if values.contains(&Some(false)) => Some(false),
                "all" if values.contains(&None) => None,
                "all" => Some(true),
                "any" if values.contains(&Some(true)) => Some(true),
                "any" if values.contains(&None) => None,
                "any" => Some(false),
                "not" => values.first().copied().flatten().map(|v| !v),
                _ => None,
            }
        }
    }
}
pub fn is_test_gate(attr: &str, kernel_gate: bool) -> bool {
    let s = attr.trim();
    if matches!(s.rsplit("::").next(), Some("test" | "bench")) {
        return true;
    }
    let Some(inner) = s.strip_prefix("cfg(").and_then(|s| s.strip_suffix(')')) else {
        return false;
    };
    let ts = tokens(inner);
    if ts.is_empty() {
        return false;
    }
    let e = parse(&ts, &mut 0);
    eval(&e, true, kernel_gate) != Some(false) && eval(&e, false, kernel_gate) == Some(false)
}

pub type World = std::collections::BTreeSet<(String, Option<String>)>;
fn eval_closed(e: &Expr, world: &World) -> Option<bool> {
    match e {
        Expr::Atom(n, _) if n == "?" => None,
        Expr::Atom(n, v) => Some(world.contains(&(n.clone(), v.clone()))),
        Expr::Call(n, children) => {
            let values: Vec<_> = children.iter().map(|c| eval_closed(c, world)).collect();
            match n.as_str() {
                "all" if values.contains(&Some(false)) => Some(false),
                "all" if values.contains(&None) => None,
                "all" => Some(true),
                "any" if values.contains(&Some(true)) => Some(true),
                "any" if values.contains(&None) => None,
                "any" => Some(false),
                "not" => values.first().copied().flatten().map(|v| !v),
                _ => None,
            }
        }
    }
}
pub fn is_excluded(attr: &str, world: &World) -> bool {
    let s = attr.trim();
    if matches!(s.rsplit("::").next(), Some("test" | "bench")) {
        return true;
    }
    let Some(inner) = s.strip_prefix("cfg(").and_then(|s| s.strip_suffix(')')) else {
        return false;
    };
    let ts = tokens(inner);
    if ts.is_empty() {
        return false;
    }
    eval_closed(&parse(&ts, &mut 0), world) == Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worlds() {
        for s in [
            "test",
            "bench",
            "cfg(test)",
            "cfg(all(test, feature = \"x\"))",
            "cfg(not(feature = \"no-tests\"))",
        ] {
            assert!(is_test_gate(s, true), "{s}");
        }
        for s in [
            "cfg(not(test))",
            "cfg(any(test, feature = \"x\"))",
            "cfg(feature = \"x\")",
        ] {
            assert!(!is_test_gate(s, true), "{s}");
        }
        assert!(!is_test_gate("cfg(not(feature = \"no-tests\"))", false));
    }
}
