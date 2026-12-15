//! `ui` runtime for the Windows target. shortcut: stubs that panic `ui not implemented yet`, replaced by the real
//! window code in the next tasks of milestone 4.
use crate::ir::{FnBuilder, Inst::*, Module};
use crate::runtime::{k, lp};

pub fn add_ui_windows(m: &mut Module) {
    m.rodata.push(("msg_ui_stub".into(), lp(b"ui not implemented yet")));
    for &(name, n, ret) in crate::ui::RT {
        let mut f = FnBuilder::new(name, n);
        let (p, loc) = (f.vreg(), f.param(n - 1));
        f.push(AddrData(p, "msg_ui_stub".into()));
        f.push(Call(None, "rt_panic".into(), vec![p, loc]));
        let z = k(&mut f, 0);
        f.push(Ret(ret.then_some(z))); // rt_panic never returns
        m.funcs.push(f.finish());
    }
}
