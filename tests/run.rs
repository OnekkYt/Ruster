use ruster::elf;
use ruster::x86::{Asm, Reg::*};
use std::os::unix::fs::PermissionsExt;

#[test]
fn elf_exits_42() {
    let mut a = Asm::new();
    a.mov_ri(Rax, 60);
    a.mov_ri(Rdi, 42);
    a.syscall();
    let bin = elf::write_static(&a.code, &[], 0, 0);
    let path = std::env::temp_dir().join(format!("ruster_exit42_{}", std::process::id()));
    std::fs::write(&path, bin).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let status = std::process::Command::new(&path).status().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(status.code(), Some(42));
}
