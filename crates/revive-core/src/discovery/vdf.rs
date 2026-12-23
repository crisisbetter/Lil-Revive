//! Minimal parser for Valve's KeyValues text format (`.vdf`, `.acf`).
#[derive(Debug, Default)]
pub struct Node {
    pub children: Vec<(String, Value)>,
}
#[derive(Debug)]
pub enum Value {
    Text(String),
    Node(Node),
}
impl Node {
    pub fn text(&self, key: &str) -> Option<&str> {
        self.children.iter().find_map(|(k, v)| match v {
            Value::Text(t) if k.eq_ignore_ascii_case(key) => Some(t.as_str()),
            _ => None,
        })
    }
    pub fn node(&self, key: &str) -> Option<&Node> {
        self.children.iter().find_map(|(k, v)| match v {
            Value::Node(n) if k.eq_ignore_ascii_case(key) => Some(n),
            _ => None,
        })
    }
}

enum Tok {
    Str(String),
    Open,
    Close,
}

fn tokens(s: &str) -> Vec<Tok> {
    let mut out = vec![];
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '{' => out.push(Tok::Open),
            '}' => out.push(Tok::Close),
            '"' => {
                let mut t = String::new();
                while let Some(c) = it.next() {
                    match c {
                        '"' => break,
                        '\\' => match it.next() {
                            Some('n') => t.push('\n'),
                            Some('t') => t.push('\t'),
                            Some(x) => t.push(x),
                            None => {}
                        },
                        c => t.push(c),
                    }
                }
                out.push(Tok::Str(t));
            }
            '/' if it.peek() == Some(&'/') => {
                while it.next_if(|c| *c != '\n').is_some() {}
            }
            _ => {}
        }
    }
    out
}

pub fn parse(s: &str) -> Node {
    fn go(it: &mut std::iter::Peekable<std::vec::IntoIter<Tok>>, depth: usize) -> Node {
        let mut n = Node::default();
        while let Some(t) = it.next() {
            match t {
                Tok::Str(k) => match it.peek() {
                    Some(Tok::Open) if depth < 32 => {
                        it.next();
                        n.children.push((k, Value::Node(go(it, depth + 1))));
                    }
                    Some(Tok::Str(_)) => {
                        if let Some(Tok::Str(v)) = it.next() {
                            n.children.push((k, Value::Text(v)));
                        }
                    }
                    _ => {}
                },
                Tok::Close => return n,
                Tok::Open => {}
            }
        }
        n
    }
    go(&mut tokens(s).into_iter().peekable(), 0)
}
