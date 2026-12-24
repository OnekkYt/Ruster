use crate::types::Type;
use std::cell::RefCell;

#[derive(Debug, Clone)]
pub struct Program {
    pub consts: Vec<ConstDecl>,
    pub structs: Vec<StructDecl>,
    pub enums: Vec<EnumDecl>,
    pub fns: Vec<FnDecl>,
    /// Per file (index 0 = the entry): the modules that file `use`s, std ones included.
    pub uses: Vec<Vec<String>>,
}

impl Program {
    /// The constant `name` (`m.NAME` for one of module `m`), unless a local of that name hides it.
    pub fn constant(&self, name: &str) -> Option<&ConstDecl> {
        self.consts.iter().find(|c| c.name == name)
    }
}

/// `let NAME = value` outside functions. Where the name is used, the checker and lowering take the literal instead.
#[derive(Debug, Clone)]
pub struct ConstDecl {
    pub name: String,
    pub ty: Option<TypeExpr>,
    /// An `Int`, `Float`, `Str` or `Bool` literal; a negative number is a single literal.
    pub value: Expr,
    pub line: u32,
    pub col: u32,
    /// Index of the source file (0 = the entry).
    pub file: usize,
}

#[derive(Debug, Clone)]
pub struct StructDecl {
    pub name: String,
    /// (name, type, weak): a `weak` field reads as `T?` and does not keep its target alive.
    pub fields: Vec<(String, TypeExpr, bool)>,
    pub line: u32,
    pub col: u32,
    /// Index of the source file (0 = the entry).
    pub file: usize,
}

/// `variants`: (name, payload fields); an enum object stores the variant index as its tag.
#[derive(Debug, Clone)]
pub struct EnumDecl {
    pub name: String,
    pub variants: Vec<(String, Vec<(String, TypeExpr)>)>,
    pub line: u32,
    pub col: u32,
    /// Index of the source file (0 = the entry).
    pub file: usize,
}

#[derive(Debug, Clone)]
pub struct MatchArm {
    pub pat: Pattern,
    pub body: Vec<Stmt>,
    pub line: u32,
    pub col: u32,
}

#[derive(Debug, Clone)]
pub enum Pattern {
    Variant { name: String, binds: Vec<String> },
    /// `some x` / `none` on a `T?`.
    Some(String),
    None,
    /// `ok v` / `ok` (for `!`) and `err e` on a `T!`.
    Ok(Option<String>),
    Err(String),
    /// An `Int`, `Float`, `Str` or `Bool` literal; a negative number is a single literal.
    Lit(Expr),
    Wildcard,
}

#[derive(Debug, Clone)]
pub struct FnDecl {
    pub name: String,
    pub params: Vec<(String, TypeExpr)>,
    pub ret: Option<TypeExpr>,
    pub body: Vec<Stmt>,
    pub line: u32,
    pub col: u32,
    /// Index of the source file (0 = the entry).
    pub file: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeExpr {
    Name(String),
    List(Box<TypeExpr>),
    /// `map[K, V]`
    Map(Box<TypeExpr>, Box<TypeExpr>),
    /// `channel[T]`
    Channel(Box<TypeExpr>),
    /// `T?`
    Option(Box<TypeExpr>),
    /// `T!`; `-> !` is `Result(Void)`.
    Result(Box<TypeExpr>),
    /// Only inside `-> !`.
    Void,
    /// `fn(int, str) -> int`; no `->` is `None`.
    Fn(Vec<TypeExpr>, Option<Box<TypeExpr>>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinOp { Add, Sub, Mul, Div, Rem, Eq, Ne, Lt, Le, Gt, Ge, In, And, Or }

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UnOp { Neg, Not }

#[derive(Debug, Clone)]
pub struct Stmt {
    pub kind: StmtKind,
    pub line: u32,
    pub col: u32,
}

#[derive(Debug, Clone)]
pub enum StmtKind {
    Let { mutable: bool, name: String, ty: Option<TypeExpr>, value: Expr },
    Assign { target: Expr, op: Option<BinOp>, value: Expr },
    If { branches: Vec<(Expr, Vec<Stmt>)>, els: Option<Vec<Stmt>> },
    While { cond: Expr, body: Vec<Stmt> },
    ForIn { var: String, iter: Expr, body: Vec<Stmt> },
    ForRange { var: String, start: Expr, end: Expr, body: Vec<Stmt> },
    Match { subject: Expr, arms: Vec<MatchArm> },
    /// `if let name = value:` (value is a `T?`); only `else` may follow.
    IfLet { name: String, value: Expr, then: Vec<Stmt>, els: Option<Vec<Stmt>> },
    Return(Option<Expr>),
    Break,
    Continue,
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: u32,
    pub col: u32,
    /// Filled in by the type checker.
    pub ty: RefCell<Option<Type>>,
    /// Set by the type checker when this value is used where a wrapper type is expected: how to wrap it,
    /// and the wrapper type; lowering wraps the value into it.
    pub wrap: RefCell<Option<(WrapKind, Type)>>,
}

/// `T` into `T?` (some), `T!` (ok) or `T?!` (ok of some); an `error` into `T!` (err).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WrapKind { Some, Ok, OkSome, Err }

#[derive(Debug, Clone)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    Str(String),
    /// `f"..."` with at least one `{}`: its texts (`Str`) and the expressions between them.
    FStr(Vec<Expr>),
    Bool(bool),
    None,
    Name(String),
    List(Vec<Expr>),
    /// `{k: v, ...}`
    MapLit(Vec<(Expr, Expr)>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// A top-level fn, or a local of `fn` type.
    Call { name: String, args: Vec<Expr> },
    StructLit { name: String, fields: Vec<(String, Expr)> },
    EnumLit { enum_name: String, variant: String, fields: Vec<(String, Expr)> },
    Field(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Method { recv: Box<Expr>, name: String, args: Vec<Expr> },
    /// `try e` on a `T!`: the ok value, or return the error from the enclosing function.
    Try(Box<Expr>),
    /// `fn(a: int) -> int: body`: a function value that captures the variables it uses.
    Closure { params: Vec<(String, TypeExpr)>, ret: Option<TypeExpr>, body: Vec<Stmt> },
}
