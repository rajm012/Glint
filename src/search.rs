//! Launcher ranking and the inline calculator. Pure functions, no Windows calls.

/// Score `q` against `name`; higher is better, None if it does not match.
pub fn score(q: &str, name: &str) -> Option<i32> {
    let q: Vec<char> = q.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    if q.is_empty() {
        return Some(0);
    }
    // Try every start so "code" prefers the word in "Visual Studio Code" over scattered letters.
    let mut best: Option<i32> = None;
    for start in (0..n.len()).filter(|&i| n[i] == q[0]) {
        let (mut s, mut qi, mut last) = (0, 0, None::<usize>);
        for i in start..n.len() {
            if qi < q.len() && n[i] == q[qi] {
                let word = i == 0 || !n[i - 1].is_alphanumeric();
                s += if i == 0 { 14 } else if word { 10 } else { -3 };
                if last.is_some_and(|l| l + 1 == i) {
                    s += if word { 7 } else { 11 };
                }
                last = Some(i);
                qi += 1;
            }
        }
        if qi == q.len() {
            let s = s * 10 - start as i32 - n.len() as i32 / 4;
            best = Some(best.map_or(s, |b| b.max(s)));
        }
    }
    best
}

/// Rank of an answer (a sum, a timer) as opposed to a name match.
pub const EXACT: i32 = i32::MAX;
/// Letters scattered through a long name are noise once something matches properly:
/// drop anything under half the best name match. Answers always stay.
pub fn cutoff(scores: impl Iterator<Item = i32>) -> i32 {
    scores.filter(|s| *s < EXACT).max().unwrap_or(0) / 2
}

/// Evaluate `2*(3+4)^2`. None unless the whole string is an expression with an operator.
pub fn calc(s: &str) -> Option<f64> {
    let b: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    if !b.iter().any(|c| c.is_ascii_digit()) || !b.iter().skip(1).any(|c| b"+-*/%^".contains(c)) {
        return None;
    }
    let mut p = P { b: &b, i: 0, depth: 0 };
    let v = p.sum()?;
    (p.i == b.len() && v.is_finite()).then_some(v)
}
struct P<'a> {
    b: &'a [u8],
    i: usize,
    depth: u32,
}
impl P<'_> {
    fn eat(&mut self, set: &[u8]) -> Option<u8> {
        let c = *self.b.get(self.i)?;
        set.contains(&c).then(|| {
            self.i += 1;
            c
        })
    }
    fn sum(&mut self) -> Option<f64> {
        let mut v = self.prod()?;
        while let Some(o) = self.eat(b"+-") {
            let r = self.prod()?;
            v = if o == b'+' { v + r } else { v - r };
        }
        Some(v)
    }
    fn prod(&mut self) -> Option<f64> {
        let mut v = self.unary()?;
        while let Some(o) = self.eat(b"*/%") {
            let r = self.unary()?;
            v = match o {
                b'*' => v * r,
                b'/' => v / r,
                _ => v % r,
            };
        }
        Some(v)
    }
    fn unary(&mut self) -> Option<f64> {
        self.depth += 1;
        if self.depth > 200 {
            return None;
        }
        let r = if self.eat(b"-").is_some() { self.unary().map(|v| -v) } else { self.pow() };
        self.depth -= 1;
        r
    }
    fn pow(&mut self) -> Option<f64> {
        let v = self.atom()?;
        if self.eat(b"^").is_some() {
            return Some(v.powf(self.unary()?));
        }
        Some(v)
    }
    fn atom(&mut self) -> Option<f64> {
        if self.eat(b"(").is_some() {
            let v = self.sum()?;
            self.eat(b")")?;
            return Some(v);
        }
        let s = self.i;
        while self.b.get(self.i).is_some_and(|c| c.is_ascii_digit() || *c == b'.') {
            self.i += 1;
        }
        std::str::from_utf8(&self.b[s..self.i]).ok()?.parse().ok()
    }
}
/// `timer 10`, `timer 90s tea`, `timer 1h` -> seconds and label. A bare number means minutes.
pub fn timer(s: &str) -> Option<(u32, String)> {
    let r = s.trim().strip_prefix("timer ")?.trim();
    let n = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
    let v: u32 = r[..n].parse().ok()?;
    let (unit, label) = r[n..].split_once(' ').unwrap_or((&r[n..], ""));
    let k = match unit {
        "" | "m" | "min" => 60,
        "s" | "sec" => 1,
        "h" => 3600,
        _ => return None,
    };
    let t = v.checked_mul(k).filter(|t| (1..=86400).contains(t))?;
    Some((t, label.trim().to_string()))
}
pub fn mmss(s: u32) -> String {
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}
pub fn fmt_num(v: f64) -> String {
    let s = format!("{v:.8}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn top<'a>(q: &str, l: &[&'a str]) -> &'a str {
        l.iter().filter_map(|n| score(q, n).map(|s| (s, *n))).max().unwrap().1
    }
    #[test]
    fn ranking() {
        let l = ["Visual Studio Code", "Microsoft Edge", "Calculator", "Character Map", "Brave", "Command Prompt", "Calendar"];
        assert_eq!(top("vsc", &l), "Visual Studio Code");
        assert_eq!(top("code", &l), "Visual Studio Code");
        assert_eq!(top("calcu", &l), "Calculator");
        assert_eq!(top("cp", &l), "Command Prompt");
        assert_eq!(top("br", &l), "Brave");
        assert!(score("calc", "Create local library areas") < score("calc", "Calculator").map(|s| s / 2));
        assert_eq!(score("zzz", "Brave"), None);
    }
    #[test]
    fn answers_survive_the_cutoff() {
        for l in [vec![EXACT], vec![EXACT, 400, 90], vec![EXACT, -5]] {
            let c = cutoff(l.iter().copied());
            assert!(EXACT >= c && c <= 200, "{l:?}");
        }
        assert_eq!(cutoff([400, 90].into_iter()), 200);
        assert_eq!(cutoff(std::iter::empty()), 0);
    }
    #[test]
    fn timers() {
        assert_eq!(timer("timer 10"), Some((600, "".into())));
        assert_eq!(timer("timer 90s green tea"), Some((90, "green tea".into())));
        assert_eq!(timer("timer 5 eggs"), Some((300, "eggs".into())));
        for bad in ["timer", "timer x", "timer 0", "timer 5q", "timer 99999999999", "timer 4000000h"] {
            assert_eq!(timer(bad), None, "{bad}");
        }
        assert_eq!((mmss(65), mmss(3700)), ("1:05".into(), "1:01:40".into()));
    }
    #[test]
    fn arithmetic() {
        assert_eq!(calc("2*(3+4)^2"), Some(98.0));
        assert_eq!(calc("-2^2"), Some(-4.0));
        assert_eq!(calc("2^-1"), Some(0.5));
        assert_eq!(calc("10 % 4 + 1"), Some(3.0));
        for bad in ["42", "hello", "2+", "(2+3", "1/0", "c++", "2..3+1", "-5"] {
            assert_eq!(calc(bad), None, "{bad}");
        }
        assert_eq!(calc(&("(".repeat(5000) + "1+1")), None);
        assert_eq!(fmt_num(0.1 + 0.2), "0.3");
    }
}
