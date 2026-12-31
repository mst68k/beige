//! Reads HyperTalk, as much of it as has been needed. A line it does not know becomes a message, which does nothing
//! unless a handler has that name.
//!
//! [`Statement`], [`Expr`] and [`Op`] list everything that is understood. There are no errors: what cannot be read is
//! passed over. Only `on` handlers are read, not `function`, and handlers get no parameters. Lines cannot be continued with
//! `¬`, and there is no `&` for joining text.

use crate::mac::Effect;
use std::collections::BTreeMap;

/// The statements of each handler, by its name in lower case.
pub type Script = BTreeMap<String, Vec<Statement>>;

/// What stands between two values.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Op {
    /// `or`
    Or,
    /// `and`
    And,
    /// `is` or `=`
    Is,
    /// `is not` or `<>`
    IsNot,
    /// `<`
    Less,
    /// `>`
    More,
    /// `<=`
    AtMost,
    /// `>=`
    AtLeast,
    /// `is within`: a point in a rectangle.
    Within,
    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `*`
    Times,
    /// `div`
    Div,
    /// `mod`
    Mod,
}

/// Something with properties.
pub enum Object {
    /// `card button x`, perhaps `of card y`. Either is a number or a name.
    Button(Expr, Option<Expr>),
    /// `card field x`
    Field(Expr),
    /// `this card`
    Card,
    /// `card window`
    Window,
}

/// Something with a value, which is always text.
pub enum Expr {
    /// The text itself, or a number.
    Text(String),
    /// A variable, or just the word if there is none.
    Word(String),
    /// `not x`
    Not(Box<Expr>),
    /// Two values and what is between them.
    Pair(Box<Expr>, Op, Box<Expr>),
    /// Joined by commas.
    List(Vec<Expr>),
    /// `item x of y`, where commas divide the items.
    Item(Box<Expr>, Box<Expr>),
    /// `char x of y`
    Char(Box<Expr>, Box<Expr>),
    /// `the x`, or `the x of` something.
    The(String, Option<Box<Object>>),
    /// `max(x, y)` and other functions.
    Call(String, Vec<Expr>),
}

/// How often to repeat.
pub enum Times {
    /// `repeat forever`, or `repeat` alone.
    Forever,
    /// `repeat while x`
    While(Expr),
    /// `repeat with i = x to y`
    With(String, Expr, Expr),
}

/// One line of a script, or a block of them.
pub enum Statement {
    /// `global x, y`
    Global(Vec<String>),
    /// `put x into y`
    Put(Expr, String),
    /// `add x to y`
    Add(Expr, String),
    /// `subtract x from y`
    Subtract(Expr, String),
    /// `set the x of y to z`
    Set(String, Option<Object>, Expr),
    /// `show x`, or `hide x` if false.
    Show(Object, bool),
    /// `repeat`, and the lines in it.
    Repeat(Times, Vec<Statement>),
    /// `if x then`, and the lines for yes and for no.
    If(Expr, Vec<Statement>, Vec<Statement>),
    /// `exit repeat`
    ExitRepeat,
    /// `next repeat`
    NextRepeat,
    /// `exit` and the name of the handler.
    Exit,
    /// `pass`: the next script gets the message too.
    Pass,
    /// A place in the tunes of the stack, or nothing for `play stop`.
    Play(Option<usize>),
    /// `visual effect x`, for the next `go`.
    Effect(Effect),
    /// `go to card x`
    Go(Expr),
    /// `wait until x`
    WaitUntil(Expr),
    /// Anything else: the first word, sent as a message.
    Message(String),
}

/// What stands in `play "harpsichord" tempo 120 "c d e"`.
pub struct Tune {
    /// Quarter notes in a minute.
    pub tempo: f32,
    /// Such as `"c4q d e"`.
    pub notes: String,
}

#[derive(Clone, PartialEq, Debug)]
enum Token {
    Word(String),
    Text(String),
    Mark(&'static str),
}

const MARKS: [&str; 14] = [
    "<>", "<=", ">=", "<", ">", "=", "+", "-", "*", "(", ")", ",", "&", "/",
];

fn tokens(line: &str) -> Vec<Token> {
    let (mut rest, mut found) = (line.trim_start(), vec![]);
    while !rest.is_empty() && !rest.starts_with("--") {
        let word = rest
            .find(|c: char| !c.is_alphanumeric())
            .unwrap_or(rest.len());
        let used = if let Some(text) = rest.strip_prefix('"') {
            let end = text.find('"').unwrap_or(text.len());
            found.push(Token::Text(text[..end].into()));
            (end + 2).min(rest.len())
        } else if word > 0 {
            found.push(Token::Word(rest[..word].to_lowercase()));
            word
        } else if let Some(mark) = MARKS.into_iter().find(|m| rest.starts_with(m)) {
            found.push(Token::Mark(mark));
            mark.len()
        } else {
            rest.chars().next().map_or(0, char::len_utf8)
        };
        rest = rest[used..].trim_start();
    }
    found
}

/// One line, or what is left of it.
struct Line<'a>(&'a [Token]);

impl Line<'_> {
    /// Goes past these words or marks if they come next.
    fn eat(&mut self, words: &str) -> bool {
        let mut rest = self.0;
        for w in words.split(' ') {
            match rest.split_first() {
                Some((Token::Word(x), after)) if x == w => rest = after,
                Some((Token::Mark(x), after)) if *x == w => rest = after,
                _ => return false,
            }
        }
        self.0 = rest;
        true
    }
    fn word(&mut self) -> String {
        match self.0.split_first() {
            Some((Token::Word(w) | Token::Text(w), rest)) => {
                self.0 = rest;
                w.clone()
            }
            _ => String::new(),
        }
    }

    fn list(&mut self) -> Expr {
        let mut all = vec![self.expr(0)];
        while self.eat(",") {
            all.push(self.expr(0));
        }
        if all.len() == 1 {
            all.remove(0)
        } else {
            Expr::List(all)
        }
    }

    /// The operators from this level up; the later ones bind closer.
    fn expr(&mut self, level: usize) -> Expr {
        const LEVELS: [&[(&str, Op)]; 5] = [
            &[("or", Op::Or)],
            &[("and", Op::And)],
            &[
                ("is within", Op::Within),
                ("is not", Op::IsNot),
                ("is", Op::Is),
                ("=", Op::Is),
                ("<>", Op::IsNot),
                ("<=", Op::AtMost),
                (">=", Op::AtLeast),
                ("<", Op::Less),
                (">", Op::More),
            ],
            &[("+", Op::Plus), ("-", Op::Minus)],
            &[("*", Op::Times), ("div", Op::Div), ("mod", Op::Mod)],
        ];
        let Some(ops) = LEVELS.get(level) else {
            return self.factor();
        };
        let mut left = self.expr(level + 1);
        while let Some((_, op)) = ops.iter().find(|(word, _)| self.eat(word)) {
            left = Expr::Pair(Box::new(left), *op, Box::new(self.expr(level + 1)));
        }
        left
    }

    fn factor(&mut self) -> Expr {
        if self.eat("(") {
            let inside = self.expr(0);
            self.eat(")");
            return inside;
        }
        if self.eat("-") {
            return Expr::Pair(
                Box::new(Expr::Text("0".into())),
                Op::Minus,
                Box::new(self.factor()),
            );
        }
        if self.eat("not") {
            return Expr::Not(Box::new(self.factor()));
        }
        for (word, kind) in [("item", Expr::Item as fn(_, _) -> _), ("char", Expr::Char)] {
            if self.eat(word) {
                let which = self.factor();
                self.eat("of");
                return kind(Box::new(which), Box::new(self.factor()));
            }
        }
        if self.eat("the") {
            let name = self.word();
            return Expr::The(name, self.eat("of").then(|| Box::new(self.object())));
        }
        if let [Token::Text(t), ..] = self.0 {
            self.0 = &self.0[1..];
            return Expr::Text(t.clone());
        }
        let name = self.word();
        if !self.eat("(") {
            return if name == "empty" {
                Expr::Text(String::new())
            } else {
                Expr::Word(name)
            };
        }
        let given = match self.list() {
            Expr::List(all) => all,
            one => vec![one],
        };
        self.eat(")");
        Expr::Call(name, given)
    }

    fn object(&mut self) -> Object {
        if self.eat("card window") {
            Object::Window
        } else if self.eat("card button") {
            let which = self.factor();
            Object::Button(which, self.eat("of card").then(|| self.factor()))
        } else if self.eat("card field") {
            Object::Field(self.factor())
        } else {
            self.eat("this card");
            Object::Card
        }
    }
}

/// A script and what has been read of it.
struct Reader<'a> {
    lines: std::iter::Peekable<std::vec::IntoIter<Vec<Token>>>,
    tunes: &'a mut Vec<Tune>,
}

/// Adds the tunes that the script plays to `tunes`.
pub fn read(script: &str, tunes: &mut Vec<Tune>) -> Script {
    let lines: Vec<_> = script
        .split(['\r', '\n'])
        .map(tokens)
        .filter(|t| !t.is_empty())
        .collect();
    let (mut reader, mut handlers) = (
        Reader {
            lines: lines.into_iter().peekable(),
            tunes,
        },
        Script::new(),
    );
    while let Some(line) = reader.lines.next() {
        let mut line = Line(&line);
        if line.eat("on") {
            handlers.insert(line.word(), reader.block());
        }
    }
    handlers
}

impl Reader<'_> {
    /// Up to and with its `end`, or up to an `else`.
    fn block(&mut self) -> Vec<Statement> {
        let mut all = vec![];
        while let Some(line) = self.lines.next_if(|l| l[0] != Token::Word("else".into())) {
            if line[0] == Token::Word("end".into()) {
                break;
            }
            all.push(self.statement(Line(&line)));
        }
        all
    }

    /// The rest of a line, or the lines below it if there is no more on it.
    fn branch(&mut self, line: Line) -> Vec<Statement> {
        if line.0.is_empty() {
            self.block()
        } else {
            vec![self.statement(line)]
        }
    }

    fn statement(&mut self, mut l: Line) -> Statement {
        if l.eat("global") {
            let mut names = vec![l.word()];
            while l.eat(",") {
                names.push(l.word());
            }
            Statement::Global(names)
        } else if l.eat("put") {
            let what = l.expr(0);
            l.eat("into");
            Statement::Put(what, l.word())
        } else if l.eat("add") {
            let what = l.expr(0);
            l.eat("to");
            Statement::Add(what, l.word())
        } else if l.eat("subtract") {
            let what = l.expr(0);
            l.eat("from");
            Statement::Subtract(what, l.word())
        } else if l.eat("set") {
            l.eat("the");
            let name = l.word();
            let of = l.eat("of").then(|| l.object());
            l.eat("to");
            Statement::Set(name, of, l.list())
        } else if matches!(l.0, [Token::Word(verb), Token::Word(card), ..] if (verb == "show" || verb == "hide") && card == "card")
        {
            let show = l.word() == "show";
            Statement::Show(l.object(), show)
        } else if l.eat("repeat") {
            let times = if l.eat("while") {
                Times::While(l.expr(0))
            } else if l.eat("with") {
                let name = l.word();
                l.eat("=");
                let from = l.expr(0);
                l.eat("to");
                Times::With(name, from, l.expr(0))
            } else {
                Times::Forever
            };
            Statement::Repeat(times, self.block())
        } else if l.eat("if") {
            let when = l.expr(0);
            l.eat("then");
            let yes = self.branch(l);
            let no = match self.lines.next_if(|l| l[0] == Token::Word("else".into())) {
                Some(line) => self.branch(Line(&line[1..])),
                None => vec![],
            };
            Statement::If(when, yes, no)
        } else if l.eat("exit repeat") {
            Statement::ExitRepeat
        } else if l.eat("next repeat") {
            Statement::NextRepeat
        } else if l.eat("exit") {
            Statement::Exit
        } else if l.eat("pass") {
            Statement::Pass
        } else if l.eat("play stop") {
            Statement::Play(None)
        } else if l.eat("play") {
            l.word(); // the instrument: there is only the harpsichord
            l.eat("tempo");
            let tempo = l.word().parse().unwrap_or(120.0);
            self.tunes.push(Tune {
                tempo,
                notes: l.word(),
            });
            Statement::Play(Some(self.tunes.len() - 1))
        } else if l.eat("visual effect barn door open") {
            Statement::Effect(Effect::BarnOpen)
        } else if l.eat("visual effect barn door close") {
            Statement::Effect(Effect::BarnClose)
        } else if l.eat("visual effect wipe left") {
            Statement::Effect(Effect::WipeLeft)
        } else if l.eat("visual effect wipe right") {
            Statement::Effect(Effect::WipeRight)
        } else if l.eat("go to card") {
            Statement::Go(l.expr(0))
        } else if l.eat("wait until") {
            Statement::WaitUntil(l.expr(0))
        } else {
            Statement::Message(l.word())
        }
    }
}
