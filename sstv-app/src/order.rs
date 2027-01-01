//! 一覧(テンプレート画像・テキスト)の表示順。ドラッグで変えた順番を、ファイル名の並びで覚えておく。

use std::path::PathBuf;

pub fn names(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).collect()
}

/// 覚えてある順(order)に並べ替える。覚えていないもの(新しいファイル)は、元の順のまま、後ろに付く
pub fn apply_order(paths: Vec<PathBuf>, order: &[String]) -> Vec<PathBuf> {
    let mut rest = paths;
    let mut out = Vec::with_capacity(rest.len());
    for name in order {
        if let Some(i) = rest.iter().position(|p| p.file_name().is_some_and(|n| n.to_string_lossy() == name.as_str())) {
            out.push(rest.remove(i));
        }
    }
    out.extend(rest);
    out
}

/// from 番目を取り出して、to 番目に入れる(to は、取り出したあとの並びでの位置)
pub fn move_item<T>(v: &mut Vec<T>, from: usize, to: usize) {
    if from >= v.len() {
        return;
    }
    let it = v.remove(from);
    v.insert(to.min(v.len()), it);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(n: &[&str]) -> Vec<PathBuf> {
        n.iter().map(|s| PathBuf::from(format!("dir/{s}"))).collect()
    }

    #[test]
    fn saved_order_comes_first_new_files_follow() {
        let out = apply_order(p(&["a", "b", "c", "d"]), &["c".into(), "gone".into(), "a".into()]);
        assert_eq!(names(&out), ["c", "a", "b", "d"]);
        assert_eq!(names(&apply_order(p(&["a", "b"]), &[])), ["a", "b"]);
    }

    #[test]
    fn move_item_down_and_up() {
        let mut v = vec![0, 1, 2, 3];
        move_item(&mut v, 0, 2);
        assert_eq!(v, [1, 2, 0, 3]);
        move_item(&mut v, 3, 0);
        assert_eq!(v, [3, 1, 2, 0]);
        move_item(&mut v, 9, 0); // 範囲外は何もしない
        assert_eq!(v, [3, 1, 2, 0]);
        move_item(&mut v, 1, 99); // 末尾に収まる
        assert_eq!(v, [3, 2, 0, 1]);
    }
}
