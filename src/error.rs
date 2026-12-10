use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct CompileError {
    pub line: u32,
    pub col: u32,
    pub msg: String,
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

pub fn err<T>(line: u32, col: u32, msg: impl Into<String>) -> Result<T, CompileError> {
    Err(CompileError { line, col, msg: msg.into() })
}
