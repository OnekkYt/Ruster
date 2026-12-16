//! Linear IR: functions of blocks of instructions over 64-bit virtual registers.
//! Every block ends with exactly one terminator (Jump/Branch/Ret). Block 0 is the entry.
pub use crate::x86::Cond;

pub type V = u32;
pub type BlockId = u32;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum BinOp { Add, Sub, Mul, And, Or, Xor, Shl, Shr }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum FOp { Add, Sub, Mul, Div }

/// Float comparison; false when either side is NaN, except `Ne` (true).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum FCond { Eq, Ne, Lt, Le, Gt, Ge }

#[derive(Clone, Debug)]
pub enum Inst {
    Const(V, i64),
    Copy(V, V),
    /// dst, a, b; wrapping (`Mul` too); `Shr` is logical
    Bin(BinOp, V, V, V),
    /// dst, a, b, overflow block: jump there on signed overflow, else fall through
    AddO(V, V, V, BlockId),
    SubO(V, V, V, BlockId),
    MulO(V, V, V, BlockId),
    NegO(V, V, BlockId),
    /// raw idiv; lowering guarantees safe operands
    Div(V, V, V),
    Rem(V, V, V),
    /// dst = (a cond b) signed ? 1 : 0
    Cmp(Cond, V, V, V),
    /// Floats are raw f64 bits in ordinary vregs.
    FBin(FOp, V, V, V),
    FCmp(FCond, V, V, V),
    IntToF(V, V),
    /// dst, src, block to jump to when src is NaN or outside [-2^63, 2^63)
    FToInt(V, V, BlockId),
    /// flips the sign bit
    FNeg(V, V),
    /// dst = [base + off]
    Load(V, V, i32),
    /// [base + off] = src
    Store(V, i32, V),
    /// dst = zero-extended u32 at [base + off]
    Load32(V, V, i32),
    /// dword [base + off] = low 32 bits of src
    Store32(V, i32, V),
    Load8(V, V, i32),
    Store8(V, i32, V),
    /// dst = old qword at [addr]; [addr] += val
    AtomicAdd64(V, V, V),
    /// dst = zero-extended old dword at [addr]; dword [addr] += val
    AtomicAdd32(V, V, V),
    /// dst = zero-extended old dword at [addr]; if old == low32(exp) { dword [addr] = low32(des) }
    AtomicCas32(V, V, V, V),
    /// dst = zero-extended old dword at [addr]; dword [addr] = low32(val)
    AtomicXchg32(V, V, V),
    /// dst = fs:[0] (static Linux only)
    TlsFs0(V),
    /// dst, flags, stack_top, ctid_ptr, tls_ptr, entry_fn (Abi::SysV(arg)), arg (static Linux only)
    LinuxClone(V, V, V, V, V, V, V),
    Call(Option<V>, String, Vec<V>),
    /// call through an address held in a vreg
    CallInd(Option<V>, V, Vec<V>),
    AddrFunc(V, String),
    /// dst, [nr, arg1..arg6] (1-7 entries); dst receives rax
    Syscall(V, Vec<V>),
    /// address of a rodata or data symbol
    AddrData(V, String),
    /// dst, dll, symbol, integer/pointer args: a Microsoft x64 call through the import address table (Windows only)
    CallImport(Option<V>, &'static str, &'static str, Vec<V>),
    /// dst, lib, symbol, integer/pointer args, float args (f64 bits): a System V AMD64 call through the GOT (Linux UI only)
    CallSysV(Option<V>, &'static str, &'static str, Vec<V>, Vec<V>),
    Jump(BlockId),
    /// nonzero -> first
    Branch(V, BlockId, BlockId),
    Ret(Option<V>),
    /// ud2: a state lowering guarantees cannot happen (the process dies with SIGILL)
    Trap,
}

/// How a function is entered: `Internal` (args pushed, see codegen), `Win64` (Microsoft x64:
/// args in rcx, rdx, r8, r9, then stack; callee-saved registers preserved), or `SysV` (System V AMD64:
/// args in rdi, rsi, rdx, rcx, r8, r9, then stack), for OS callbacks.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Abi { Internal, Win64, SysV }

pub struct Func {
    pub name: String,
    pub params: Vec<V>,
    pub blocks: Vec<Vec<Inst>>,
    pub nvregs: u32,
    pub abi: Abi,
}

pub struct Module {
    pub funcs: Vec<Func>,
    pub rodata: Vec<(String, Vec<u8>)>,
    /// (rodata symbol, byte offset, function): the function's absolute address is written there.
    pub rodata_funcs: Vec<(String, usize, String)>,
    /// zeroed items: (name, size)
    pub data: Vec<(String, u64)>,
}

pub struct FnBuilder {
    name: String,
    nparams: u32,
    nvregs: u32,
    blocks: Vec<Vec<Inst>>,
    cur: usize,
}

impl FnBuilder {
    pub fn new(name: &str, nparams: u32) -> FnBuilder {
        FnBuilder { name: name.into(), nparams, nvregs: nparams, blocks: vec![vec![]], cur: 0 }
    }
    pub fn param(&self, i: u32) -> V { assert!(i < self.nparams); i }
    pub fn vreg(&mut self) -> V { self.nvregs += 1; self.nvregs - 1 }
    pub fn block(&mut self) -> BlockId { self.blocks.push(vec![]); (self.blocks.len() - 1) as BlockId }
    pub fn switch_to(&mut self, b: BlockId) { self.cur = b as usize; }
    pub fn push(&mut self, i: Inst) { self.blocks[self.cur].push(i); }
    pub fn finish(self) -> Func {
        Func { name: self.name, params: (0..self.nparams).collect(), blocks: self.blocks, nvregs: self.nvregs, abi: Abi::Internal }
    }
}

/// Drop the functions `entry` cannot reach through calls, function addresses or rodata function addresses.
pub fn retain_reachable(m: &mut Module, entry: &str) {
    let by_name: std::collections::HashMap<&str, &Func> = m.funcs.iter().map(|f| (f.name.as_str(), f)).collect();
    let mut todo: Vec<&str> = m.rodata_funcs.iter().map(|(_, _, f)| f.as_str()).chain([entry]).collect();
    let mut live: std::collections::HashSet<&str> = todo.iter().copied().collect();
    while let Some(n) = todo.pop() {
        for inst in by_name.get(n).into_iter().flat_map(|f| f.blocks.iter().flatten()) {
            if let Inst::Call(_, t, _) | Inst::AddrFunc(_, t) = inst {
                if live.insert(t) { todo.push(t) }
            }
        }
    }
    let live: std::collections::HashSet<String> = live.into_iter().map(String::from).collect();
    m.funcs.retain(|f| live.contains(&f.name));
}
