use beige::hypertalk::{read, Expr, Op, Statement, Times};

#[test]
fn a_script() {
    let mut tunes = vec![];
    let s = read(
        "on mouseUp -- a comment\r  global a, b\r  repeat with i = 1 to 3\r    if i is not 2 then next repeat\r    else\r      put a + b * 2 into c\r    end if\r  end repeat\r  play \"harpsichord\" tempo 200 \"c d e\"\rend mouseUp\r\ron idle\r  pass idle\rend idle",
        &mut tunes,
    );
    assert_eq!(s.keys().collect::<Vec<_>>(), ["idle", "mouseup"]);
    assert!(matches!(s["idle"][..], [Statement::Pass]));
    let [Statement::Global(names), Statement::Repeat(Times::With(i, ..), all), Statement::Play(Some(0))] =
        &s["mouseup"][..]
    else {
        panic!()
    };
    assert_eq!((names.join(" ").as_str(), i.as_str()), ("a b", "i"));
    let [Statement::If(Expr::Pair(_, Op::IsNot, _), yes, no)] = &all[..] else {
        panic!()
    };
    assert!(matches!(yes[..], [Statement::NextRepeat]));
    let [Statement::Put(Expr::Pair(_, Op::Plus, right), c)] = &no[..] else {
        panic!()
    };
    assert!(matches!(**right, Expr::Pair(_, Op::Times, _)) && c == "c");
    assert_eq!((tunes[0].tempo, tunes[0].notes.as_str()), (200.0, "c d e"));
}
