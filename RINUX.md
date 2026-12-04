# Rinux User-Space ABI and Executable Guide

This document describes, from the point of view of an external developer, how to
build an ELF executable that Rinux can load and run, and what that program can
expect from the kernel. It is derived from the current source tree; when the
source and this document disagree, the source wins.

Rinux is a small monolithic x86-64 kernel written in Rust (`no_std`, no
external crates). It boots through Multiboot2/GRUB, mounts an ext2 filesystem
from an attached ATA disk, and runs one userspace program: an ELF executable
loaded by the kernel. There is no in-tree libc, no shell, no dynamic linker,
and no userspace build recipe. This document supplies the missing userspace
contract.

---

## 1. Executive summary

A Rinux executable is:

- an ELF64, little-endian, `ET_EXEC` (not PIE) file for `EM_X86_64`;
- linked at fixed addresses inside the 64 KiB program window at
  `0x0000_0080_0000_0000`;
- statically linked, with no interpreter and no dynamic relocations;
- using only the `syscall` instruction for kernel services;
- free of floating point, SSE/AVX, TLS, and libc assumptions;
- loaded with `argc`/`argv`/`envp` on a 16 KiB stack, but **no auxiliary
  vector**;
- limited to 256 KiB of file size and 64 KiB of mapped image.

The rest of this document explains each of these points precisely.

---

## 2. Boot flow and what starts a user program

The kernel boot path is:

1. GRUB loads `build/rinux.elf` (Multiboot2) and jumps to `_start`.
2. `rust_main` initializes serial/VGA, the Multiboot2 parser, the frame
   allocator and kernel heap, the GDT/TSS, `syscall` MSRs, the PIC/IDT, PIT,
   PS/2, and ATA.
3. It reads the MBR of the first IDE disk, finds the first partition with type
   `0x83`, and mounts it as ext2 read-write.
4. It creates the scheduler and spawns `kernel_init` as PID 1.
5. `kernel_init` tries the `init=` command-line path first, then, in order,
   `/sbin/init`, `/etc/init`, `/bin/init`, `/bin/sh`. The first candidate that
   loads successfully replaces PID 1's address space and enters ring 3.
6. If no candidate works, the kernel panics with
   `No working init found. Try passing init= option to kernel.`

Consequences for a user program:

- The program is normally installed at one of those paths, or selected with
  `init=/absolute/path` on the kernel command line.
- The `init=` path must be absolute. `execve` itself accepts relative paths
  (they resolve from the filesystem root), but init discovery requires a
  leading `/`.
- The initial `argv` for init is `[path]` (`argc == 1`); the initial `envp` is
  empty. There is no shell and no environment inherited from the bootloader.
- PID 1 must never exit. Exiting PID 1 panics the kernel
  (`Attempted to kill init!`), and returning from `_start` is undefined
  behaviour. An init that finishes its work should loop forever, or `execve`
  a program that never exits.
- The kernel command line is parsed for `init=`, `root=`, `console=`,
  `loglevel=`, and `selftest=`. `root=` is currently only logged: the kernel
  always mounts the first MBR partition of type `0x83` on the first ATA disk.

The kernel prints diagnostic lines to the console for `fork`, `execve`,
`waitpid`, and process exit. They are interleaved with program output; this is
normal.

---

## 3. Execution environment

- x86-64 long mode, ring 3, 4 KiB pages, NX enabled.
- One CPU, no SMP. The scheduler is preemptive round-robin with a 100 ms
  timeslice (PIT at 100 Hz, 10 ticks per slice).
- Up to 32 processes (including PID 1), 16 file descriptors per process, and
  32 pipe wait-queue slots.
- Interrupts are enabled in user mode (`RFLAGS.IF = 1`). The `syscall`
  instruction masks `IF`, `TF`, and `DF` on entry; the kernel restores the
  user flags on return.
- **No floating point or SIMD.** The kernel target is soft-float
  (`-mmx,-sse,+soft-float`), and the boot path does not set `CR4.OSFXSR`, so
  SSE/AVX instructions raise `#UD` in ring 3. The kernel also does not
  save/restore x87 or SIMD state across context switches. Compile user code
  with floating point and SIMD disabled, and avoid them entirely.
- **No TLS.** `FS`/`GS` bases are zero and there is no `arch_prctl`. Do not use
  thread-local storage, stack canaries that read `%fs:0x28`, or libc `errno`.
- **No libc.** There is no libc in the image and no dynamic loader. Programs
  must provide their own `_start`, syscall wrappers, memory routines, and
  string routines.
- **No threads.** There is no `clone`; concurrency comes from `fork`.
- **No job control.** Stop signals are treated as ignore, and there is no
  process-group or session model.
- **No auxiliary vector.** At process entry the stack contains only `argc`,
  `argv[]`, `NULL`, `envp[]`, `NULL`. There is no `AT_*` array after it.
- **No `int 0x80`.** Only the `syscall`/`sysretq` path is implemented.
  Executing `int 0x80` reaches an unexpected-interrupt handler and halts the
  kernel.
- **Privileged instructions halt the kernel.** Ring-3 `cli`, `hlt`, `in`,
  `out`, bad segment loads, and other `#GP`-class faults are **not** converted
  to signals; the kernel prints a register dump and halts. Only `#DE`, `#DB`,
  `#BP`, `#UD`, `#AC`, and `#PF` become signals (see §8.7).

---

## 4. User virtual address space

Rinux uses a single user PML4 slot. The layout is fixed and identical for
every process:

```
0x0000_0100_0000_0000  USER_TOP (end of PML4 slot 1)
        ...
0x0000_0080_0020_0000  STACK_TOP
0x0000_0080_001F_C000  STACK_BASE     16 KiB stack, RW, NX
0x0000_0080_0010_1000  trampoline end
0x0000_0080_0010_0000  TRAMPOLINE_BASE 4 KiB sigreturn trampoline, R-X
0x0000_0080_000F_F000  MMAP_TOP       anonymous mmap arena grows down from here
        ...
0x0000_0080_0001_0000  PROGRAM_BASE + 64 KiB = heap_start = MMAP_BOTTOM
0x0000_0080_0000_0000  PROGRAM_BASE   64 KiB program window
```

Exact constants (`src/mm/uaccess.rs`, `src/mm/vma.rs`):

| Region | Start | Size | Protection | Notes |
|---|---|---|---|---|
| Program window | `0x0000_0080_0000_0000` | 64 KiB (16 pages) | from `PT_LOAD` flags | all `PT_LOAD` segments must fit here |
| `brk` heap | `0x0000_0080_0001_0000` | grows up | RW, NX | starts empty (`brk == heap_start`) |
| Anonymous `mmap` arena | `0x0000_0080_0001_0000` .. `0x0000_0080_000F_F000` | — | per `mmap` | allocated top-down |
| `rt_sigreturn` trampoline | `0x0000_0080_0010_0000` | 4 KiB | R-X | kernel-provided code |
| User stack | `0x0000_0080_001F_C000` | 16 KiB (4 pages) | RW, NX | `STACK_TOP = 0x80_0020_0000` |
| Unused gap | `0x80_0010_1000` .. `0x80_001F_C000` | — | unmapped | outside the arena; only `MAP_FIXED` can reach it |

Notes:

- The program window is only 64 KiB. Your entire image — headers, text,
  rodata, data, and bss — must fit in it at page granularity.
- Pages inside the window that are not covered by a `PT_LOAD` segment are
  unmapped. The heap starts at the *end of the window*, not at the end of your
  segments.
- `MAP_FIXED` may map anywhere in `[PROGRAM_BASE, USER_TOP)` that is page
  aligned and does not intersect the trampoline, the stack, or the live heap.
  It may replace your own program mappings (including code) — the kernel does
  not protect them.
- `mmap` without `MAP_FIXED` uses the supplied address as a hint only if it is
  page aligned and the range is free; otherwise it picks the highest free gap
  in the arena. Successive mappings therefore tend to grow downward.
- The heap grows up from `heap_start`; anonymous mappings grow down from
  `MMAP_TOP`. They share the same arena, so a large heap can prevent later
  `mmap`s and vice versa. `brk` fails silently (returns the old break) on
  collision.
- `munmap`/`mprotect` refuse to touch the trampoline, the stack, and the live
  heap (`EINVAL`).

---

## 5. ELF format accepted by the loader

The loader (`src/fs/elf.rs`, `src/fs/binfmt_elf.rs`) is deliberately strict and
small. It does not use section headers, relocations, `PT_INTERP`, `PT_DYNAMIC`,
`PT_GNU_*`, or `p_align`.

### 5.1 File-level requirements

| Check | Requirement | Failure errno |
|---|---|---|
| File type | regular file | `EISDIR` |
| File size | `1 ..= 262144` bytes | `ENOEXEC` |
| `e_ident[0..4]` | `7F 45 4C 46` (`\x7FELF`) | `ENOEXEC` |
| `EI_CLASS` | `ELFCLASS64` (2) | `ENOEXEC` |
| `EI_DATA` | `ELFDATA2LSB` (1) | `ENOEXEC` |
| `EI_VERSION` | `EV_CURRENT` (1) | `ENOEXEC` |
| `e_type` | `ET_EXEC` (2) | `ENOEXEC` |
| `e_machine` | `EM_X86_64` (62) | `ENOEXEC` |
| `e_version` | `1` | `ENOEXEC` |
| `e_ehsize` | exactly `64` | `ENOEXEC` |
| `e_phentsize` | exactly `56` | `ENOEXEC` |
| `e_phnum` | `1 ..= 16` (counts **all** headers) | `ENOEXEC` |
| Program header table | entirely inside the file | `ENOEXEC` |

### 5.2 Program header requirements

Only `PT_LOAD` (type `1`) is loaded. Every other header is skipped, but it
still counts toward the 16-header limit.

For each `PT_LOAD`:

| Field | Requirement |
|---|---|
| `p_flags` | subset of `PF_R (4) | PF_W (2) | PF_X (1)`; other bits → `ENOEXEC` |
| `p_filesz` | `<= p_memsz` |
| `[p_offset, p_offset + p_filesz)` | inside the file |
| `p_memsz != 0` | page range `[p_vaddr & ~0xFFF, align_up(p_vaddr + p_memsz, 4096))` must lie inside the 64 KiB program window |
| Overlap | no two non-empty `PT_LOAD` segments may share a page |
| Entry | `e_entry` must lie in `[p_vaddr, p_vaddr + p_memsz)` of some `PT_LOAD` with `PF_X` and `p_memsz != 0` |

There must be at least one `PT_LOAD` segment.

### 5.3 How segments are mapped

For each non-empty `PT_LOAD`, the loader:

1. Iterates every page in `[page_start, page_end)`.
2. Allocates a zeroed physical frame.
3. Copies the part of the segment that comes from the file, i.e.
   `[p_vaddr, p_vaddr + p_filesz)`, into the correct offset of the page.
4. Maps the page user-accessible with:
   - read always allowed (x86 has no read-disable bit),
   - writable iff `PF_W`,
   - executable iff `PF_X`; otherwise NX.
5. Records a VMA with `PROT_READ` plus `PROT_WRITE`/`PROT_EXEC` accordingly.

The bytes between `p_filesz` and `p_memsz` (`.bss`) are zero because the whole
page was zeroed first. If `p_vaddr` is not page aligned, the bytes before
`p_vaddr` in the first page are zero too.

`p_align` is ignored. Section headers, `PT_PHDR`, `PT_GNU_STACK`,
`PT_GNU_RELRO`, and `PT_INTERP` are ignored. RELRO is not applied; the stack is
always NX.

### 5.4 Consequences and recommendations

- Link with `-static -no-pie`, `ET_EXEC`, at addresses inside
  `[0x80_0000_0000, 0x80_0001_0000)`.
- Keep text and data in separate `PT_LOAD` segments aligned to 4 KiB; two
  segments that share a page are rejected.
- The whole image is at most 64 KiB. If you need more code/data, use `brk` or
  `mmap` at runtime, or split functionality into multiple executables invoked
  with `execve`.
- There is no interpreter, so a dynamically linked binary will load (its
  `PT_LOAD`s are valid) but crash when it reaches an unresolved PLT entry.
  Always link statically.
- The loader copies file bytes only; it does not apply relocations.
- File size is limited to 256 KiB, which is ample for a 64 KiB image.

---

## 6. Process entry state

On entry (`src/arch/x86_64/context.S`, `src/syscall/mod.rs`):

| Item | Value |
|---|---|
| `rip` | `e_entry` from the ELF |
| `rsp` | pointer to the initial stack (see below) |
| `rflags` | `0x202` (`IF = 1`, reserved bit 1 set) |
| `cs` | `0x33` (user code, RPL 3) |
| `ss` | `0x2B` (user data, RPL 3) |
| all general-purpose registers | zero (`rax`, `rbx`, `rcx`, `rdx`, `rsi`, `rdi`, `rbp`, `r8`..`r15`) |
| `fs`, `gs` | selector `0x10` with zero base; no TLS |

`rsp` is 16-byte aligned (`rsp % 16 == 0`). This is **not** the usual
"function entry" convention (`rsp % 16 == 8` after a `call`). If your `_start`
is written in C, either write a tiny assembly `_start` that does `call kmain`,
or adjust `rsp` before calling C code. The sample in §7 does the former.

### 6.1 Initial stack layout

`build_stack` writes strings from the top of the stack downward, then the
pointer arrays, then aligns down to 16 bytes:

```
rsp ->  argc                       (u64)
        argv[0]                    (u64 pointer to string)
        ...
        argv[argc-1]
        NULL
        envp[0]
        ...
        envp[envc-1]
        NULL
        <strings, growing upward toward STACK_TOP>
```

There is **no** auxiliary vector and no `AT_NULL`. `argv`/`envp` strings are
NUL-terminated UTF-8, copied from the caller of `execve` (or from the kernel
for init).

Limits (`src/fs/elf.rs`, `src/syscall/mod.rs`):

- at most 16 `argv` entries and 16 `envp` entries;
- each string at most 256 bytes including the NUL (255 characters);
- total string bytes at most 8192 (including NULs);
- the stack pointer must stay at least 256 bytes above `STACK_BASE`.

The stack itself is 16 KiB. A maximal `argv`/`envp` consumes roughly 8.5 KiB,
leaving little room for the program. Keep arguments short.

---

## 7. Building an executable

### 7.1 Linker script

```ld
/* rinux.ld */
ENTRY(_start)
PHDRS
{
    text PT_LOAD FLAGS(5);   /* R-X */
    data PT_LOAD FLAGS(6);   /* RW- */
}
SECTIONS
{
    . = 0x0000008000000000;

    .text : {
        *(.text.start)
        *(.text .text.*)
    } :text

    .rodata : {
        *(.rodata .rodata.*)
    } :text

    . = ALIGN(4096);

    .data : {
        *(.data .data.*)
    } :data

    .bss : {
        *(.bss .bss.*)
        *(COMMON)
    } :data

    /DISCARD/ : {
        *(.comment)
        *(.note*)
        *(.eh_frame*)
    }
}
```

`PHDRS` keeps the output to two `PT_LOAD` segments. Keep the total below
64 KiB; `ld` will fail the loader's window check otherwise.

### 7.2 Minimal assembly program

```asm
/* hello.S */
.section .text.start, "ax"
.global _start
_start:
    mov  $1, %rax           /* write */
    mov  $1, %rdi           /* stdout */
    lea  message(%rip), %rsi
    mov  $message_len, %rdx
    syscall                 /* rax = 1 on success, negative errno on error */

    mov  $60, %rax          /* exit */
    xor  %rdi, %rdi         /* status 0 */
    syscall

1:  jmp 1b                  /* unreachable; exit never returns */

.section .rodata
message:
    .ascii "hello from rinux\n"
.set message_len, . - message
```

Build and inspect:

```sh
as --64 -o hello.o hello.S
ld -nostdlib -static -no-pie -T rinux.ld -o hello hello.o
readelf -h hello   # Type: EXEC, Machine: Advanced Micro Devices X86-64
readelf -l hello   # two LOAD segments, no INTERP, addresses 0x8000000000...
```

### 7.3 Minimal C program

Because there is no libc, `_start` is yours. The simplest reliable pattern is
a tiny assembly entry that calls C:

```asm
/* start.S */
.section .text.start, "ax"
.global _start
_start:
    xor %rbp, %rbp
    call kmain
    hlt
```

```c
/* hello.c */
typedef unsigned long u64;

static long syscall3(long nr, long a, long b, long c)
{
    long ret;
    __asm__ volatile("syscall"
                     : "=a"(ret)
                     : "a"(nr), "D"(a), "S"(b), "d"(c)
                     : "rcx", "r11", "memory");
    return ret;
}

static u64 strlen(const char *s)
{
    u64 n = 0;
    while (s[n]) n++;
    return n;
}

void kmain(void)
{
    const char msg[] = "hello from rinux\n";
    syscall3(1, 1, (long)msg, (long)(sizeof(msg) - 1));
    syscall3(60, 0, 0, 0);
    for (;;) { }
}
```

Compile and link:

```sh
gcc -c -O2 -ffreestanding -fno-builtin -fno-stack-protector \
    -fno-pic -mno-sse -mno-sse2 -mno-avx -msoft-float \
    -o hello.o hello.c
as --64 -o start.o start.S
ld -nostdlib -static -no-pie -T rinux.ld -o hello start.o hello.o
```

Important compiler flags:

- `-fno-pic -no-pie`: the kernel only accepts `ET_EXEC`.
- `-mno-sse -mno-sse2 -mno-avx -msoft-float`: SSE raises `#UD` because
  `CR4.OSFXSR` is clear; floating point state is not preserved.
- `-fno-stack-protector`: stack canaries read `%fs:0x28`, which is not set up.
- `-ffreestanding -fno-builtin`: GCC may otherwise emit `memcpy`/`memset`
  calls; provide your own or avoid constructs that need them. If you link
  `libgcc`, verify it does not use SSE.

For six-argument syscalls, use `r10`, `r8`, `r9` for arguments 4–6:

```c
static long syscall6(long nr, long a, long b, long c,
                     long d, long e, long f)
{
    register long r10 __asm__("r10") = d;
    register long r8  __asm__("r8")  = e;
    register long r9  __asm__("r9")  = f;
    long ret;
    __asm__ volatile("syscall"
                     : "=a"(ret)
                     : "a"(nr), "D"(a), "S"(b), "d"(c),
                       "r"(r10), "r"(r8), "r"(r9)
                     : "rcx", "r11", "memory");
    return ret;
}
```

### 7.4 Rust

Rust works with a custom target and a `no_std` crate, but it is more involved:

- a target JSON based on `x86_64-unknown-none` with
  `"features": "-mmx,-sse,+soft-float"`, `"panic-strategy": "abort"`,
  `"relocation-model": "static"`, and no PIE;
- `#![no_std] #![no_main]`, `#[panic_handler]`, and a `_start` symbol;
- a linker script like the one above, passed with
  `-C link-arg=-T rinux.ld -C link-arg=-nostdlib`;
- `compiler_builtins` with the `mem` feature (or your own `memcpy`/`memset`)
  and no `std`, no `alloc` unless you implement a global allocator;
- `-C target-feature=-sse,-sse2,+soft-float` and no floating point.

Assembly or freestanding C is usually the fastest route for a first program.

### 7.5 Verifying an image

```sh
readelf -h hello
readelf -l hello
#  - e_type must be EXEC
#  - e_machine must be X86-64
#  - no INTERP segment
#  - all LOAD vaddrs inside 0x8000000000 .. 0x8000010000
#  - no two LOAD segments share a page
```

A simple runtime check is to boot with `init=/hello` and look for the program's
output on the serial console.

---

## 8. System call interface

### 8.1 Calling convention

- Instruction: `syscall`.
- Number: `rax`.
- Arguments: `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9` (in that order).
- Return: `rax`. A negative value `-errno` means failure.
- Clobbered by the hardware/return path: `rcx` and `r11` (the `syscall`
  instruction overwrites them with the return RIP and RFLAGS; `sysretq`
  consumes them). Treat them as volatile across every syscall.
- All other registers are preserved, except where a syscall documents
  otherwise (`execve` resets the whole user context; the `fork` child returns
  with `rax = 0`).
- The kernel validates user pointers against the live VMA map. Bad pointers
  produce `EFAULT`, not a kernel fault.
- Syscalls do not restart automatically. Blocking calls return `-EINTR` when a
  signal arrives, unless the handler uses `SA_RESTART` (see §9).

Error encoding (`src/syscall/abi.rs`):

```c
long r = syscall(...);
if (r < 0) {
    int err = (int)-r;   /* positive errno */
}
```

### 8.2 Syscall table

| nr | name | arguments | return |
|---:|---|---|---|
| 0 | `read` | `fd, buf, count` | bytes read, 0 at EOF, negative errno |
| 1 | `write` | `fd, buf, count` | bytes written, negative errno |
| 2 | `open` | `path, flags, mode` | fd, negative errno |
| 3 | `close` | `fd` | 0, negative errno |
| 4 | `stat` | `path, statbuf` | 0, negative errno |
| 8 | `lseek` | `fd, offset, whence` | new offset, negative errno |
| 9 | `mmap` | `addr, length, prot, flags, fd, offset` | base address, negative errno |
| 10 | `mprotect` | `addr, length, prot` | 0, negative errno |
| 11 | `munmap` | `addr, length` | 0, negative errno |
| 12 | `brk` | `addr` | resulting break (never negative except `ESRCH`) |
| 13 | `rt_sigaction` | `sig, act, oldact, sigsetsize` | 0, negative errno |
| 14 | `rt_sigprocmask` | `how, set, oldset, sigsetsize` | 0, negative errno |
| 15 | `rt_sigreturn` | — | does not return normally |
| 22 | `pipe` | `fds` (pointer to `int[2]`) | 0, negative errno |
| 32 | `dup` | `oldfd` | new fd, negative errno |
| 33 | `dup2` | `oldfd, newfd` | `newfd`, negative errno |
| 39 | `getpid` | — | PID |
| 57 | `fork` | — | child PID in parent, 0 in child |
| 59 | `execve` | `path, argv, envp` | does not return on success |
| 60 | `exit` | `status` | does not return |
| 61 | `waitpid` | `pid, status, options` | reaped PID, 0 for `WNOHANG`, negative errno |
| 62 | `kill` | `pid, sig` | 0, negative errno |
| 72 | `fcntl` | `fd, cmd, arg` | command-dependent |
| 76 | `truncate` | `path, length` | 0, negative errno |
| 77 | `ftruncate` | `fd, length` | 0, negative errno |
| 82 | `rename` | `oldpath, newpath` | 0, negative errno |
| 83 | `mkdir` | `path, mode` | 0, negative errno |
| 84 | `rmdir` | `path` | 0, negative errno |
| 87 | `unlink` | `path` | 0, negative errno |
| 162 | `sync` | — | 0, negative errno |
| 292 | `dup3` | `oldfd, newfd, flags` | `newfd`, negative errno |

Any other number returns `-ENOSYS`. In particular there is no `getppid`,
`getuid`, `getgid`, `uname`, `getcwd`, `chdir`, `getdents`, `fstat`, `access`,
`chmod`, `link`, `symlink`, `readlink`, `ioctl`, `nanosleep`, `gettimeofday`,
`arch_prctl`, `clone`, `socket`, or `mount`.

### 8.3 `read`

```c
long read(int fd, void *buf, unsigned long count);
```

- `count > 4096` → `EINVAL`. Use at most 4 KiB per call.
- `count == 0` → 0 (after descriptor lookup).
- Invalid/closed fd → `EBADF`.
- Buffer must be writable for `count` bytes (except the keyboard case, which
  validates one byte) → `EFAULT`.
- **fd 0 (keyboard):** returns one translated ASCII byte per call. Blocks when
  no key is available. Returns `EAGAIN` if the keyboard waiter queue is full,
  `EIO` on internal failure, `EINTR` if an interrupting signal arrives.
  `Enter` is `'\n'`, `Backspace` is `0x08`, `Tab` is `0x09`, `Escape` is
  `0x1B`. There is no echo, no line editing, and no `Ctrl-C` handling (only
  Shift is tracked; Ctrl/Alt are ignored).
- **fd 1/2 (console):** `EINVAL`; the console is write-only.
- **Regular file:** requires read access (`O_WRONLY` → `EBADF`). Reads from the
  shared file offset and advances it. Returns a short count at EOF, 0 at or
  past EOF. Reading a directory → `EISDIR`.
- **Pipe read end:** returns available bytes (at most `count`). Blocks when the
  pipe is empty and at least one writer exists. Returns 0 (EOF) when the pipe
  is empty and no writer remains. A read on the write end → `EBADF`. A short
  read is normal.
- Regular-file I/O is not interruptible; pipe and keyboard I/O are.

### 8.4 `write`

```c
long write(int fd, const void *buf, unsigned long count);
```

- `count > 4096` → `EINVAL`.
- `count == 0` → 0.
- Invalid/closed fd → `EBADF`.
- Buffer must be readable for `count` bytes → `EFAULT`.
- **fd 1/2 (console):** writes every byte to both the serial port and the VGA
  text buffer, returns `count`. Writes from different processes are not
  atomic; output can interleave. Newline is translated to CRLF on serial.
- **fd 0 (keyboard):** `EBADF`.
- **Regular file:** requires write access (`O_RDONLY` → `EBADF`). Writes at the
  shared offset and advances it. With `O_APPEND`, appends atomically under the
  VFS lock and sets the offset to the new end. A short write is possible on a
  device error; the return value is the number of bytes committed. Writing a
  directory → `EISDIR`.
- **Pipe write end:** may write a prefix (short write) when the ring has some
  space. Blocks when the ring is full. If no reader remains, returns `-EPIPE`
  and queues `SIGPIPE` (default action: terminate). A write on the read end →
  `EBADF`.
- Writing past EOF creates a zero-filled hole; the ext2 driver zeroes the gap.

### 8.5 `open`, `close`, `stat`, `lseek`

```c
int open(const char *path, int flags, int mode);
int close(int fd);
int stat(const char *path, struct rinux_stat *st);
long lseek(int fd, long offset, int whence);
```

`open` flags (Linux x86-64 values, `src/fs/vfs.rs`):

| Flag | Value | Meaning |
|---|---:|---|
| `O_RDONLY` | `0` | read-only |
| `O_WRONLY` | `1` | write-only |
| `O_RDWR` | `2` | read-write |
| `O_ACCMODE` | `3` | access-mode mask |
| `O_CREAT` | `0100` | create the file if missing |
| `O_EXCL` | `0200` | with `O_CREAT`, fail if it exists |
| `O_TRUNC` | `01000` | truncate to zero |
| `O_APPEND` | `02000` | append on every write |
| `O_NONBLOCK` | `04000` | stored but **has no effect** |
| `O_DSYNC` | `010000` | accepted, no extra behaviour |
| `O_SYNC` | `04010000` | accepted, no extra behaviour |
| `O_CLOEXEC` | `02000000` | close on `execve` |

- Unknown flag bits → `EINVAL`.
- `O_TRUNC` without write access → `EACCES`.
- `mode == 0` defaults to `0644` for files and `0755` for `mkdir`; otherwise
  the low 12 bits are used. There is no `umask`.
- `O_CREAT` creates the final component; the parent must exist.
- `O_CREAT|O_EXCL` on an existing path → `EEXIST`.
- Opening a directory read-only succeeds, but `read` on it fails with
  `EISDIR`. Opening a directory with `O_CREAT`, `O_TRUNC`, or write access →
  `EISDIR`.
- Paths are resolved from the filesystem root. There is no current working
  directory; `"foo"` and `"/foo"` name the same file. The path must be valid
  UTF-8 and at most 255 characters (256 bytes including the NUL); otherwise
  `EINVAL`/`ENAMETOOLONG`.
- `close` on fd 0, 1, or 2 always fails with `EBADF`; those descriptors cannot
  be closed (but `dup2` may replace them). Invalid/closed fd → `EBADF`.
- `stat` is path-based; there is no `fstat`. It writes this 24-byte structure:

```c
struct rinux_stat {
    unsigned int  ino;    /* ext2 inode number */
    unsigned int  mode;   /* permission/mode bits */
    unsigned long size;   /* file size in bytes */
    unsigned int  kind;   /* 0 = other, 1 = regular, 2 = directory */
    unsigned int  pad;    /* 0 */
};
```

  The buffer must be writable for 24 bytes, else `EFAULT`.
- `lseek` only works on file descriptors (including directory descriptors);
  pipes and console/keyboard return `EINVAL`. `whence` is `0` (SET), `1`
  (CUR), or `2` (END); the result must be non-negative, else `EINVAL`. Seeking
  past EOF is allowed.

Permissions are not enforced: there are no UIDs/GIDs, and `mode` is stored and
reported but never checked.

### 8.6 Memory management

```c
void *mmap(void *addr, unsigned long length, int prot, int flags, int fd, long offset);
int   mprotect(void *addr, unsigned long length, int prot);
int   munmap(void *addr, unsigned long length);
void *brk(void *addr);
```

`prot` bits: `PROT_NONE=0`, `PROT_READ=1`, `PROT_WRITE=2`, `PROT_EXEC=4`.

`mmap` flags: `MAP_SHARED=0x01`, `MAP_PRIVATE=0x02`, `MAP_FIXED=0x10`,
`MAP_ANONYMOUS=0x20`, `MAP_POPULATE=0x8000`. Supported mask is
`0x8032` (`PRIVATE|ANONYMOUS|FIXED|POPULATE`).

- Only anonymous private mappings are implemented. `MAP_PRIVATE` is required;
  without `MAP_ANONYMOUS` the call returns `ENOSYS`; `MAP_SHARED` returns
  `EINVAL`. `fd` and `offset` are ignored.
- `length == 0`, invalid `prot`/`flags`, or a bad `MAP_FIXED` range →
  `EINVAL`.
- `length` is rounded up to a page.
- Without `MAP_FIXED`, `addr` is a hint: a page-aligned hint inside
  `[0x80_0001_0000, 0x80_000F_F000)` is used if the whole range is free;
  otherwise the highest fitting gap is chosen.
- With `MAP_FIXED`, `addr` must be page aligned, at least `PROGRAM_BASE`, and
  the range must not overlap the trampoline, the stack, or the live heap.
  Existing mappings in the range are replaced (including your own code/data).
- Without `MAP_POPULATE`, pages are lazy and demand-filled with zeroes on
  first access. With `MAP_POPULATE`, they are allocated eagerly. `PROT_NONE`
  mappings never have present pages.
- On success `mmap` returns the base address (always positive).
- `mprotect` requires the range to be fully mapped (`ENOMEM` otherwise), page
  aligned, and outside the trampoline/stack/heap (`EINVAL`). `PROT_NONE`
  removes the pages, so changing back to a readable protection later yields
  fresh zero pages, not the old contents. Adding `PROT_EXEC` is allowed.
- `munmap` requires a page-aligned address; `length` is rounded up. It may
  split a mapping. Unmapping an unmapped hole succeeds. It refuses the
  trampoline, stack, and live heap (`EINVAL`).
- `brk(0)` returns the current break. The initial break is
  `0x80_0001_0000`. A request below `heap_start` or one that would collide
  with another mapping is not an error: the kernel returns the current break
  unchanged. Growth maps zero pages; shrinking unmaps pages. Always compare
  the return value with the requested address.

### 8.7 Signals

```c
int rt_sigaction(int sig, const struct rinux_sigaction *act,
                 struct rinux_sigaction *oldact, unsigned long sigsetsize);
int rt_sigprocmask(int how, const unsigned long *set,
                   unsigned long *oldset, unsigned long sigsetsize);
```

- `sigsetsize` must be exactly 8; anything else → `EINVAL`.
- `sigset_t` is a single `u64`; bit `sig-1` represents signal `sig`. Bits
  outside 1..=31 are ignored.
- `struct rinux_sigaction` is 32 bytes:

```c
struct rinux_sigaction {
    unsigned long handler;   /* 0 = SIG_DFL, 1 = SIG_IGN, else a user address */
    unsigned long flags;
    unsigned long restorer;  /* used only with SA_RESTORER */
    unsigned long mask;      /* extra signals blocked in the handler */
};
```

- `handler == 0` is the default action, `1` is ignore, and any other value must
  be executable in the current address space (`EFAULT`/`EINVAL` otherwise).
- `SIGKILL` and `SIGSTOP` cannot be queried or changed: `EINVAL`.
- Unknown `sa_flags` bits → `EINVAL`.
- `rt_sigprocmask` `how`: `SIG_BLOCK=0`, `SIG_UNBLOCK=1`, `SIG_SETMASK=2`.
  `SIGKILL`/`SIGSTOP` are silently removed from the mask.
- `oldact`/`oldset` may be `NULL` to query without changing anything.

Supported `sa_flags` (`src/proc/signal.rs`):

| Flag | Value | Behaviour |
|---|---:|---|
| `SA_NOCLDSTOP` | `0x00000001` | accepted, no effect (no job control) |
| `SA_NOCLDWAIT` | `0x00000002` | accepted, no effect (children still become zombies) |
| `SA_SIGINFO` | `0x00000004` | accepted; arguments are always passed anyway |
| `SA_RESTORER` | `0x04000000` | use `restorer` as the handler return address |
| `SA_ONSTACK` | `0x08000000` | accepted, **ignored**; delivery always uses the fixed stack |
| `SA_RESTART` | `0x10000000` | transparently restart interrupted `read`/`write`/`waitpid` |
| `SA_NODEFER` | `0x40000000` | do not auto-block the signal in its handler |
| `SA_RESETHAND` | `0x80000000` | reset the disposition to `SIG_DFL` on entry |

Signal numbers and default actions (`src/proc/signal.rs`):

| # | Name | Default | # | Name | Default |
|---:|---|---|---:|---|---|
| 1 | `SIGHUP` | terminate | 17 | `SIGCHLD` | ignore |
| 2 | `SIGINT` | terminate | 18 | `SIGCONT` | ignore |
| 3 | `SIGQUIT` | terminate + core | 19 | `SIGSTOP` | stop (treated as ignore) |
| 4 | `SIGILL` | terminate + core | 20 | `SIGTSTP` | stop (treated as ignore) |
| 5 | `SIGTRAP` | terminate + core | 21 | `SIGTTIN` | stop (treated as ignore) |
| 6 | `SIGABRT` | terminate + core | 22 | `SIGTTOU` | stop (treated as ignore) |
| 7 | `SIGBUS` | terminate + core | 23 | `SIGURG` | ignore |
| 8 | `SIGFPE` | terminate + core | 24 | `SIGXCPU` | terminate + core |
| 9 | `SIGKILL` | terminate (uncatchable) | 25 | `SIGXFSZ` | terminate + core |
| 10 | `SIGUSR1` | terminate | 26 | `SIGVTALRM` | terminate |
| 11 | `SIGSEGV` | terminate + core | 27 | `SIGPROF` | terminate |
| 12 | `SIGUSR2` | terminate | 28 | `SIGWINCH` | ignore |
| 13 | `SIGPIPE` | terminate | 29 | `SIGIO` | terminate |
| 14 | `SIGALRM` | terminate | 30 | `SIGPWR` | terminate |
| 15 | `SIGTERM` | terminate | 31 | `SIGSYS` | terminate + core |
| 16 | `SIGSTKFLT` | terminate | | | |

"Stop" is not implemented: those signals are discarded, as if ignored.
`SIGKILL` is still uncatchable and kills the process.

### 8.8 `fork`, `execve`, `waitpid`, `exit`, `kill`, `getpid`

See §10 for the process model. Syscall-specific details:

- `fork()` takes no arguments. The parent receives the child PID; the child
  receives 0 from the same `syscall` instruction. The child resumes with the
  parent's user registers except `rax = 0`.
- `execve(path, argv, envp)` replaces the image in place. `argv`/`envp` may be
  `NULL`; each is an array of pointers terminated by `NULL`. Limits are those
  of §6.1. On success it never returns. On failure the old image is untouched
  and an errno is returned. There is no shebang support and no `PATH` search.
- `waitpid(pid, status, options)`:
  - `pid == -1`: any child;
  - `pid > 0`: that child;
  - anything else (including `0` and `< -1`): `EINVAL`;
  - `options` may be `0` or `WNOHANG` (`1`); other bits → `EINVAL`;
  - `status` must be a writable 4-byte buffer even for `WNOHANG`;
  - returns the child PID, 0 if `WNOHANG` and no child has exited, `-ECHILD`
    if there is no matching child, `-EINTR` if interrupted by a signal.
- `exit(status)` never returns. Only the low 8 bits of `status` are reported
  to the parent: wait status is `(status & 0xFF) << 8`.
- `kill(pid, sig)`:
  - `sig == 0` performs an existence/permission check;
  - `pid > 0` targets that process; `pid == 0` targets the caller;
  - `pid == -1` broadcasts to every process except PID 1 and the caller;
  - other negative PIDs → `EINVAL` (no process groups);
  - invalid signal numbers → `EINVAL`;
  - only PID 1 may signal PID 1; everyone else gets `EPERM`;
  - unknown target → `ESRCH`.
- `getpid()` returns the caller's PID.

### 8.9 File and directory mutation

```c
int truncate(const char *path, unsigned long length);
int ftruncate(int fd, unsigned long length);
int rename(const char *oldpath, const char *newpath);
int mkdir(const char *path, int mode);
int rmdir(const char *path);
int unlink(const char *path);
int sync(void);
```

- `length` is interpreted as a signed 64-bit value; negative → `EINVAL`.
- `truncate` is path-based. `ftruncate` requires a regular-file descriptor
  (`EBADF` otherwise) with write access (`EINVAL` for `O_RDONLY`).
- Growing a file creates a sparse zero-filled hole; shrinking zeroes the new
  tail and frees blocks.
- `mkdir` creates a directory; existing path → `EEXIST`; missing parent →
  `ENOENT`; `mode == 0` defaults to `0755`.
- `rmdir` requires an empty directory; non-directory → `ENOTDIR`; non-empty →
  `ENOTEMPTY`.
- `unlink` removes a non-directory entry; directory → `EISDIR`. If the inode
  is still open, its blocks survive until the last descriptor closes.
- `rename` is POSIX-like: same or different parent, replaces an existing
  regular file with a regular file, replaces an empty directory with an empty
  directory, refuses file/directory mismatches (`EISDIR`/`ENOTDIR`), refuses
  moving a directory into its own subtree (`EINVAL`), and treats
  `rename(p, p)` as success.
- `sync` flushes dirty metadata and the superblock.
- Directories carrying the ext2 `EXT2_INDEX_FL` (htree) flag cannot be mutated
  by this driver; such operations return `EOPNOTSUPP`.

### 8.10 Pipes

```c
int pipe(int fds[2]);   /* fds[0] = read end, fds[1] = write end */
```

- Both descriptors are installed at the lowest free slots and are inherited
  across `fork`; the ring buffer is shared through `Arc`s.
- Capacity is 4096 bytes.
- A write may be short (returns the prefix that fit). It blocks only when the
  ring is completely full. A read returns whatever is available and blocks
  only when the ring is empty and a writer exists. EOF is returned when the
  ring is empty and every write end is closed.
- Closing the last writer wakes blocked readers; closing the last reader wakes
  blocked writers.
- A write with no readers returns `-EPIPE` and raises `SIGPIPE`.
- A read on the write end or a write on the read end returns `EBADF`.
- Up to 32 pipes can exist at once (the scheduler's wait-queue table);
  exceeding that returns `ENFILE`.
- `O_NONBLOCK` does not make pipe I/O non-blocking; the syscall layer always
  blocks when it must.

### 8.11 Descriptor duplication and `fcntl`

```c
int dup(int oldfd);
int dup2(int oldfd, int newfd);
int dup3(int oldfd, int newfd, int flags);
int fcntl(int fd, int cmd, long arg);
```

- `dup` installs a copy at the lowest free descriptor.
- `dup2` installs at exactly `newfd`, replacing it; `dup2(fd, fd)` validates
  `fd` and is a no-op (it does not clear `FD_CLOEXEC`); `newfd >= 16` →
  `EBADF`.
- `dup3` rejects `oldfd == newfd` and any flag other than `O_CLOEXEC`
  (`EINVAL`).
- A duplicated descriptor shares the same open file description, hence the
  same offset and status flags. `FD_CLOEXEC` is per descriptor.
- `fcntl` commands: `F_DUPFD=0`, `F_GETFD=1`, `F_SETFD=2`, `F_GETFL=3`,
  `F_SETFL=4`, `F_DUPFD_CLOEXEC=1030`.
  - `F_DUPFD`/`F_DUPFD_CLOEXEC` with a negative or `>= 16` argument →
    `EINVAL`; otherwise the lowest free fd `>= arg`.
  - `F_GETFD`/`F_SETFD` read/write the per-descriptor flags; only
    `FD_CLOEXEC` (`1`) is stored.
  - `F_GETFL` returns the description flags (including `O_APPEND`,
    `O_NONBLOCK`, and the access mode, but not `O_CLOEXEC`).
  - `F_SETFL` can change only `O_APPEND` and `O_NONBLOCK`; the access mode and
    creation flags are preserved.
- The descriptor table holds 16 entries (`0..15`). Full table → `EMFILE`.

---

## 9. Signals in detail

### 9.1 Delivery

Signals are delivered only on the way back to ring 3:

- at the end of a syscall (`sysretq` path), and
- at the end of any interrupt that interrupted ring-3 code (`iretq` path).

The PIT fires every 10 ms, so a signal aimed at a CPU-bound program is
normally delivered within about 10 ms. A blocking syscall checks for an
interrupting signal and returns `-EINTR` (unless restarted).

At most one handler frame is set up per return. Pending signals remain pending
until their turn.

### 9.2 Handler ABI

When a caught signal is delivered:

| Register | Value |
|---|---|
| `rip` | `sa_handler` |
| `rsp` | address of the signal frame (16-byte aligned, with `rsp % 16 == 8`) |
| `rdi` | signal number |
| `rsi` | pointer to `siginfo_t` |
| `rdx` | pointer to `SigContext` (not a full Linux `ucontext_t`) |
| `rax` | 0 |
| `[rsp]` | return address: the trampoline, or `sa_restorer` with `SA_RESTORER` |

The handler runs with the interrupted code's red zone (128 bytes below the old
`rsp`) preserved. It may return with a normal `ret`; that pops the restorer
address and enters the kernel trampoline at `0x80_0010_0000`, which executes:

```asm
mov rax, 15    ; SYS_rt_sigreturn
syscall
ud2
```

A handler that returns normally therefore restores the interrupted context.
Do not call `rt_sigreturn` yourself unless you preserve `rsp` exactly.

The signal frame is 216 bytes and is laid out as:

| Offset | Field |
|---:|---|
| 0 | `restorer` (u64) |
| 8 | `SigContext` (160 bytes: 20 u64 registers) |
| 168 | `saved_mask` (u64) |
| 176 | `signo` (u64) |
| 184 | `siginfo_t` (24 bytes) |
| 208 | magic `0x5349474E414C4652` |

`SigContext` register order:

```
r15, r14, r13, r12, r11, r10, r9, r8, rbp,
rdi, rsi, rdx, rcx, rbx, rax, rip, cs, rflags, rsp, ss
```

`rt_sigreturn` validates the magic, the signal number, `cs == 0x33`,
`ss == 0x2B`, an executable `rip`, and an `rsp` inside the fixed stack. A
corrupt frame terminates the process with `SIGSEGV`; it is not delivered to a
handler.

### 9.3 `siginfo_t`

```c
struct rinux_siginfo {
    int    signo;
    int    errno;
    int    code;
    int    pad;
    unsigned long addr;
};
```

Common `code` values:

| Code | Value | Meaning |
|---|---:|---|
| `SI_USER` | 0 | sent by `kill` |
| `SI_KERNEL` | 0x80 | kernel-generated (`SIGPIPE`, faults) |
| `SEGV_MAPERR` | 1 | page fault on an unmapped address |
| `SEGV_ACCERR` | 2 | protection violation (including `PROT_NONE`) |
| `FPE_INTDIV` | 1 | integer divide by zero |
| `TRAP_BRKPT` | 1 | breakpoint |
| `TRAP_TRACE` | 2 | debug trap |
| `ILL_ILLOPC` | 2 | illegal opcode (including SSE `#UD`) |
| `BUS_ADRALN` | 1 | alignment check |
| `CLD_EXITED` | 1 | `SIGCHLD`: child exited |
| `CLD_KILLED` | 2 | `SIGCHLD`: child killed by a signal |
| `CLD_DUMPED` | 3 | `SIGCHLD`: child killed with a core-dump default |

For `SIGCHLD`, `addr` packs `pid | (status << 32)`, where `status` is the exit
code or terminating signal.

### 9.4 Signal semantics and caveats

- Standard signals are not queued: at most one instance of each signal is
  pending. A second `kill` of the same signal while it is pending is lost.
- `SA_RESTART`: only `read`, `write`, and `waitpid` are restartable. The
  delivery rewinds the saved `rip` by 2 (the length of `syscall`) and restores
  the syscall number in `rax`, so after `rt_sigreturn` the syscall executes
  again. Without `SA_RESTART`, the interrupted syscall returns `-EINTR` after
  the handler returns.
- Without `SA_NODEFER`, the delivered signal is blocked while its handler
  runs; `sa_mask` is added on top. `SIGKILL`/`SIGSTOP` are never blocked.
- `SA_RESETHAND` resets the disposition to `SIG_DFL` before the handler runs.
- Handler nesting is limited to 8 frames. Beyond that, the signal's default
  action is applied (fatal for most signals).
- If there is no room on the stack for a 216-byte frame plus the red zone and
  a 64-byte margin, the default action is applied instead.
- `SA_ONSTACK` is ignored; there is no `sigaltstack`.
- `execve` resets caught dispositions to `SIG_DFL`, keeps ignored
  dispositions, keeps the blocked mask, and discards pending signals.
- `fork` inherits dispositions and the blocked mask, but not pending signals
  or handler nesting.
- Default actions: "terminate" leaves a zombie with a signal wait status;
  "terminate + core" sets bit 7 in the wait status but does not write a core
  file (there is no writable core-dump path); "ignore" and "stop" discard the
  signal.

### 9.5 Synchronous faults

| CPU exception | Signal | `si_code` |
|---|---|---|
| `#DE` divide error | `SIGFPE` | `FPE_INTDIV` |
| `#DB` debug | `SIGTRAP` | `TRAP_TRACE` |
| `#BP` breakpoint | `SIGTRAP` | `TRAP_BRKPT` |
| `#UD` invalid opcode | `SIGILL` | `ILL_ILLOPC` |
| `#AC` alignment check | `SIGBUS` | `BUS_ADRALN` |
| `#PF` page fault | `SIGSEGV` | `SEGV_MAPERR` if not present, `SEGV_ACCERR` otherwise |

All other exceptions (notably `#GP`, `#SS`, `#NP`, `#DF`, `#MF`, `#XM`) are
**not** converted to signals. They print a kernel register dump and halt the
machine. In particular, executing `cli`, `hlt`, `in`, `out`, or loading a bad
segment selector from ring 3 will stop the whole system.

COW write faults and demand-paging faults are resolved transparently before
the signal path; they do not produce a signal when the access is valid.

---

## 10. Process model

### 10.1 `fork`

- Clones the caller's address space with copy-on-write: writable present pages
  become read-only/COW in both parent and child; read-only pages are shared by
  reference; pages that were still lazy at fork are fault-filled independently
  by each side.
- Clones the VMA map, heap bounds, descriptor table, signal dispositions, and
  blocked mask. Pending signals and handler nesting are not inherited.
- Descriptors are shared, not copied: both processes use the same open file
  descriptions and therefore the same file offsets; pipe endpoints are shared
  too.
- The child returns 0 from `fork`; the parent receives the child PID.
- Limits: at most 32 processes. Failure modes: `EAGAIN` for no free process
  slot, exhausted PID space, or a full ready queue; `ENOMEM` for memory.
- Forked children are independent processes, not threads: they have separate
  address spaces (COW), separate signal states, and separate `brk`/`mmap`
  layouts.

### 10.2 `execve`

- Replaces the current address space, VMA map, heap, and signal state, while
  preserving the PID, parent link, and descriptor table.
- Closes descriptors marked `FD_CLOEXEC` after the new image is committed.
- Resets caught signal dispositions to `SIG_DFL`, keeps ignored dispositions,
  keeps the blocked mask, discards pending signals, and resets handler depth.
- Resets the program break to `0x80_0001_0000`.
- On success, the caller's registers are zeroed and execution starts at
  `e_entry` with the new stack. On failure, returns an errno and the old image
  continues.
- There is no `#!` interpreter and no `PATH` search; the path is used as given.

### 10.3 `waitpid`, zombies, and orphans

- A process that exits becomes a zombie: its user mappings and descriptors are
  released immediately, but its PID, exit status, and kernel stack remain
  until the parent reaps it.
- Only the original parent can reap a child. Orphans (children of a dead
  process) are reparented to PID 1.
- PID 1 receives `SIGCHLD` for children it forked itself, but reparented
  orphans do not generate a synthetic `SIGCHLD` for it; the `waitpid` wakeup
  is independent of the signal. An init process should still call
  `waitpid(-1, ..., WNOHANG)` periodically (or block in `waitpid`) to reap
  orphans; otherwise the 32-process table fills and `fork` starts failing with
  `EAGAIN`.
- `SIGCHLD` is ignored by default, so a parent that does not wait is not
  interrupted by it.
- Wait status encoding:

```c
if ((status & 0x7f) == 0) {
    /* normal exit: exit code is (status >> 8) & 0xff */
} else {
    /* killed by signal: signal = status & 0x7f, core dump = status & 0x80 */
}
```

- Exiting PID 1 panics the kernel.

---

## 11. Filesystem and descriptor details

- The root filesystem is an ext2 volume inside the first MBR partition of type
  `0x83` on the first ATA disk. The kernel mounts it read-write.
- There is no VFS mount table, no `/proc`, no `/dev`, and no device nodes.
  Regular files and directories are the only node types exposed; other ext2
  inode types are reported as `FileType::Other`.
- Directory listing is not exposed to userspace: there is no `getdents`
  syscall. You must know the names you want to open.
- There is no current working directory. All paths are resolved from the root;
  a relative path is effectively root-relative.
- Path components are separated by `/`; empty components are ignored. The path
  must be valid UTF-8.
- Maximum path length: 255 characters (the syscall layer scans up to 256 bytes
  including the NUL).
- Maximum name length per component: 255 bytes (ext2 limit).
- File permissions, UIDs, and GIDs are not enforced or exposed. `stat` returns
  `mode` and `ino`, but nothing checks them.
- `open` returns the lowest free descriptor. Descriptors 0, 1, and 2 are
  preinstalled as keyboard, console, and console. They cannot be closed, but
  they can be replaced with `dup2`.
- Descriptor table size is 16. Each process has its own table; `fork` copies
  it, `execve` keeps it (minus `FD_CLOEXEC`).
- The same open file description is shared by `dup*`, `fcntl(F_DUPFD*)`, and
  `fork`, so the offset and `O_APPEND`/`O_NONBLOCK` state are shared. A
  separate `open` creates a separate description and offset.
- File I/O holds the description lock across the read/write and the offset
  update, so descriptors of one description cannot interleave offsets.
- `O_APPEND` is atomic with respect to other writers through the VFS lock.
- There is no `O_NONBLOCK` implementation: reads on regular files never block,
  and pipe/keyboard reads always block when they must.
- The console is both serial and VGA. `write` to fd 1/2 emits every byte to
  both. Kernel log lines share the same console, so output interleaves.
- The keyboard returns translated ASCII (scancode set 1), one byte per read.
  It does not echo. The buffer holds 64 bytes; keys typed while it is full are
  dropped.

---

## 12. Unsupported features and porting notes

| Feature | Status / workaround |
|---|---|
| libc, crt0, dynamic linker | not available; write your own `_start` and syscalls |
| PIE / shared libraries | not supported; link `ET_EXEC`, static |
| `PT_INTERP`, shebang scripts | ignored / unsupported; use ELF only |
| floating point, SSE, AVX | not supported; compile with soft-float and `-mno-sse*` |
| TLS, `%fs`/`%gs` base | not set up; avoid thread-locals and stack canaries |
| threads (`clone`) | not available; use `fork` |
| `mmap` file-backed/shared | not implemented; anonymous private only |
| `O_NONBLOCK` | stored but ignored |
| `getdents`, `chdir`, `getcwd` | not implemented |
| `fstat`, `access`, `chmod`, `chown` | not implemented; use path `stat` |
| `ioctl`, `uname`, `gettimeofday`, `nanosleep` | not implemented |
| `getppid`, `getuid`, `getgid` | not implemented |
| signals 32–64, real-time signals | not implemented (1..=31 only) |
| job control, process groups, sessions | not implemented |
| `sigaltstack`, `SA_ONSTACK` | not implemented; fixed stack only |
| core dumps | only the wait-status bit is set; no file is written |
| `int 0x80`, `sysenter` | not supported; use `syscall` |
| SMP, APIC, multiple CPUs | not supported |
| device files, sockets, pipes beyond `pipe(2)` | not supported |
| `mmap` with `MAP_SHARED` | `EINVAL` |
| changing `root=` | parsed and logged only; first type-0x83 partition is mounted |
| htree-indexed directories | mountable, but mutation returns `EOPNOTSUPP` |

Porting a small C program usually means:

1. replace libc calls with syscall wrappers;
2. provide `_start` and a minimal `memcpy`/`memset` if needed;
3. replace `printf` with a small formatter over `write(1, ...)`;
4. avoid `malloc` or implement it on top of `brk`/`mmap`;
5. avoid `errno` globals and thread-local state;
6. keep the image under 64 KiB and all I/O buffers under 4 KiB per call.

---

## 13. Building a root filesystem and running

The repository's `build.sh` menu option 3 creates a 32 MiB image with an MBR,
one partition starting at sector 2048 (1 MiB) of type `0x83`, and an ext2
filesystem. The same steps can be done manually:

```sh
# 1. Create the disk image.
dd if=/dev/zero of=build/rootfs.img bs=1M count=32

# 2. Create an MBR with one Linux (0x83) partition at 1 MiB.
echo "label: dos" | sfdisk build/rootfs.img
echo "start=2048, type=83" | sfdisk -N1 build/rootfs.img

# 3. Attach it through a loop device and format the partition.
sudo losetup --find --partscan --show build/rootfs.img   # prints /dev/loopN
sudo mkfs.ext2 -b 1024 -I 128 -L rinux-root -m 0 /dev/loopNp1

# 4. Install the program.
sudo mkdir -p /mnt/rinux
sudo mount /dev/loopNp1 /mnt/rinux
sudo mkdir -p /mnt/rinux/sbin /mnt/rinux/bin /mnt/rinux/etc
sudo cp hello /mnt/rinux/sbin/init      # or /bin/init, /etc/init, /bin/sh
sudo umount /mnt/rinux
sudo losetup -d /dev/loopN
```

Build the kernel and boot:

```sh
make image
make run ROOTFS=build/rootfs.img
```

Use a specific program instead of installing it as init:

```sh
make run ROOTFS=build/rootfs.img KERNEL_CMDLINE='root=/dev/hda1 init=/hello'
```

Headless smoke test (no keyboard input):

```sh
timeout 10 make run \
  QEMU='qemu-system-x86_64 -display none' \
  ROOTFS=build/rootfs.img
```

`make run` boots the ISO plus the rootfs as an IDE disk and attaches serial to
stdio. Look for:

```
Rinux 0.1.0
...
ext2: volume "...", block size ...
Run /sbin/init as init process
```

and then your program's output. The timeout exits with status 124.

---

## 14. Troubleshooting

| Symptom | Likely cause |
|---|---|
| `No working init found` | program is not at a fallback path and `init=` is absent/wrong; or every candidate failed to load |
| `Failed to execute /x (error 8)` | `ENOEXEC`: not ELF64/ET_EXEC/x86-64, bad `e_ehsize`/`e_phentsize`, a segment outside the window, overlapping segments, or entry not in an executable segment |
| `Failed to execute /x (error 2)` | `ENOENT`: path not found in the ext2 image |
| `Failed to execute /x (error 13)` | `EACCES`: e.g. `O_TRUNC` without write access during loading? (loader uses plain read; check file type/path) |
| `Failed to execute /x (error 12)` | `ENOMEM`: frame allocation failed while building the image |
| `Failed to execute /x (error 7)` | `E2BIG`: too many/long `argv`/`envp` |
| program prints nothing, kernel keeps running | program blocked in `read(0, ...)` (no keyboard in headless mode), or output went only to VGA |
| immediate `SIGSEGV` | bad pointer, jumping outside an executable mapping, stack overflow, or `PROT_NONE` access |
| immediate `SIGILL` | SSE/AVX instruction (`#UD`) or an illegal opcode |
| kernel prints `EXCEPTION ... vector=13` and halts | ring-3 `#GP`: privileged instruction, bad segment, non-canonical address, etc. |
| kernel prints `EXCEPTION ... vector=14` and halts | a page fault that could not be resolved in ring 0 (kernel bug or a user pointer used after validation) |
| `Attempted to kill init!` | PID 1 called `exit` or returned from its entry point |
| `fork` starts failing with `EAGAIN` | 32-process table full, usually unreaped zombies; call `waitpid` |
| `write` returns `-EPIPE` and the process dies | pipe write with no reader; `SIGPIPE` default action |
| `open` returns `-EINVAL` | unsupported flag bits, invalid path encoding, or bad `mmap` arguments |
| `mmap` returns `-ENOMEM` | arena full, heap collision, or out of frames |
| `mprotect` returns `-ENOMEM` | range not fully mapped (hole) |

Kernel diagnostics use positive errno values in `Failed to execute ... (error
N)`, while syscalls return negative values.

---

## Appendix A: Constants

| Constant | Value |
|---|---|
| `PROGRAM_BASE` | `0x0000_0080_0000_0000` |
| `PROGRAM_SIZE` | 64 KiB (16 pages) |
| `heap_start` | `0x0000_0080_0001_0000` |
| `MMAP_BOTTOM` | `0x0000_0080_0001_0000` |
| `MMAP_TOP` | `0x0000_0080_000F_F000` |
| `TRAMPOLINE_BASE` | `0x0000_0080_0010_0000` |
| `TRAMPOLINE_SIZE` | 4 KiB |
| `STACK_BASE` | `0x0000_0080_001F_C000` |
| `STACK_TOP` | `0x0000_0080_0020_0000` |
| `STACK_SIZE` | 16 KiB (4 pages) |
| `USER_TOP` | `0x0000_0100_0000_0000` |
| user CS / SS | `0x33` / `0x2B` |
| kernel CS / SS | `0x08` / `0x10` |
| initial RFLAGS | `0x202` |
| page size | 4096 |
| `MAX_FDS` | 16 |
| `MAX_PROCESSES` | 32 |
| `MAX_PIPES` | 32 |
| `MAX_IO` | 4096 bytes per `read`/`write` |
| `MAX_PATH_BYTES` | 256 (255 characters + NUL) |
| `MAX_ELF_FILE` | 262144 bytes |
| `MAX_SEGMENTS` (program headers) | 16 |
| `MAX_ARGS` / `MAX_ENV` | 16 / 16 |
| `MAX_ARG_BYTES` | 8192 |
| `MAX_STRING` | 256 bytes including NUL |
| `PIPE_CAPACITY` | 4096 bytes |
| `SIGNAL_FRAME_SIZE` | 216 bytes |
| `MAX_SIGNAL_DEPTH` | 8 |
| `SIGSET_SIZE` | 8 bytes |
| timeslice | 100 ms (10 ticks at 100 Hz) |
| kernel stack per process | 16 KiB |
| managed physical memory | first 1 GiB |

## Appendix B: errno values

| Name | Value | Name | Value |
|---|---:|---|---:|
| `EPERM` | 1 | `ENOMEM` | 12 |
| `ENOENT` | 2 | `EACCES` | 13 |
| `ESRCH` | 3 | `EFAULT` | 14 |
| `EINTR` | 4 | `EBUSY` | 16 |
| `EIO` | 5 | `EEXIST` | 17 |
| `E2BIG` | 7 | `ENOTDIR` | 20 |
| `ENOEXEC` | 8 | `EISDIR` | 21 |
| `EBADF` | 9 | `EINVAL` | 22 |
| `ECHILD` | 10 | `ENFILE` | 23 |
| `EAGAIN` | 11 | `EMFILE` | 24 |
| `EFBIG` | 27 | `ENOSPC` | 28 |
| `EROFS` | 30 | `EPIPE` | 32 |
| `ENAMETOOLONG` | 36 | `ENOSYS` | 38 |
| `ENOTEMPTY` | 39 | `EOPNOTSUPP` | 95 |

## Appendix C: Minimal complete example

`hello.S`:

```asm
.section .text.start, "ax"
.global _start
_start:
    mov  $1, %rax
    mov  $1, %rdi
    lea  message(%rip), %rsi
    mov  $message_len, %rdx
    syscall
    mov  $60, %rax
    xor  %rdi, %rdi
    syscall
1:  jmp 1b

.section .rodata
message:
    .ascii "hello from rinux\n"
.set message_len, . - message
```

`rinux.ld` as in §7.1. Build:

```sh
as --64 -o hello.o hello.S
ld -nostdlib -static -no-pie -T rinux.ld -o hello hello.o
```

Install as `/sbin/init` in the rootfs (or boot with `init=/hello`). Expected
serial output:

```
Rinux 0.1.0
...
Run /sbin/init as init process
hello from rinux
```

The program then exits, which panics PID 1. For a usable init, replace the
final `exit` with an infinite loop, or `execve` a long-running program.
