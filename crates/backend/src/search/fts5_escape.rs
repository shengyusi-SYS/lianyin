//! FTS5 字符串转义：外层双引号包裹，内部 `"` 复制为 `""`。
//!
//! 这是 FTS5 MATCH 语法中唯一的引号语义，覆盖所有特殊字符（空格、`*`、`AND`/`OR`/`NOT`、
//! `:`、`(`、`)` 等）。所有拼接到 MATCH 表达式的终端 token 都必须走这个函数。

pub fn fts5_quote(tok: &str) -> String {
    let mut s = String::with_capacity(tok.len() + 2);
    s.push('"');
    for ch in tok.chars() {
        if ch == '"' {
            s.push('"');
            s.push('"');
        } else {
            s.push(ch);
        }
    }
    s.push('"');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain() {
        assert_eq!(fts5_quote("abc"), "\"abc\"");
    }

    #[test]
    fn embeds_double_quote() {
        assert_eq!(fts5_quote("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn keeps_special_chars() {
        // 空格 / * / AND / OR / : / ( / ) 等全部不需要额外处理
        assert_eq!(fts5_quote("a b*c AND d"), "\"a b*c AND d\"");
    }
}
