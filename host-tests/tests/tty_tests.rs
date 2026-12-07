use hosttest::tty::{
    TtySignal, TtyState, Termios, Winsize,
    ICANON, ECHO, ECHOE, ECHOK, ISIG, ICRNL, IGNCR, OPOST, ONLCR,
    NOFLSH, VINTR, VQUIT, VERASE, VKILL, VEOF, VSUSP, VMIN,
    TCGETS, TCSETS, TIOCGWINSZ, TIOCSWINSZ, TIOCGPGRP, TIOCSPGRP,
};

fn make_tty() -> TtyState {
    TtyState::new()
}

fn feed(tty: &mut TtyState, s: &[u8]) {
    for &b in s {
        tty.input_byte(b);
    }
}

fn read_all(tty: &mut TtyState) -> Vec<u8> {
    let mut buf = vec![0u8; 512];
    let n = tty.cooked_read(&mut buf);
    buf.truncate(n);
    buf
}

#[test]
fn canonical_line_read() {
    let mut tty = make_tty();
    feed(&mut tty, b"hello\n");
    let got = read_all(&mut tty);
    assert_eq!(got, b"hello\n");
}

#[test]
fn canonical_partial_reads() {
    let mut tty = make_tty();
    feed(&mut tty, b"hello\n");
    let mut buf = [0u8; 3];
    let n = tty.cooked_read(&mut buf);
    assert_eq!(n, 3);
    assert_eq!(&buf[..3], b"hel");
    let rest = read_all(&mut tty);
    assert_eq!(rest, b"lo\n");
}

#[test]
fn backspace_erases_last_char() {
    let mut tty = make_tty();
    feed(&mut tty, b"ab");
    tty.input_byte(0x7f);
    feed(&mut tty, b"\n");
    let got = read_all(&mut tty);
    assert_eq!(got, b"a\n");
}

#[test]
fn backspace_0x08_also_erases() {
    let mut tty = make_tty();
    feed(&mut tty, b"ab");
    tty.input_byte(0x08);
    feed(&mut tty, b"\n");
    let got = read_all(&mut tty);
    assert_eq!(got, b"a\n");
}

#[test]
fn backspace_on_empty_line_does_nothing() {
    let mut tty = make_tty();
    tty.input_byte(0x7f);
    tty.input_byte(0x7f);
    feed(&mut tty, b"x\n");
    let got = read_all(&mut tty);
    assert_eq!(got, b"x\n");
}

#[test]
fn ctrl_u_kills_line() {
    let mut tty = make_tty();
    feed(&mut tty, b"hello");
    tty.input_byte(0x15);
    feed(&mut tty, b"ok\n");
    let got = read_all(&mut tty);
    assert_eq!(got, b"ok\n");
}

#[test]
fn ctrl_d_eof_with_pending_bytes() {
    let mut tty = make_tty();
    feed(&mut tty, b"hi");
    tty.input_byte(0x04);
    assert!(tty.cooked_available());
    let got = read_all(&mut tty);
    assert_eq!(got, b"hi");
}

#[test]
fn ctrl_d_eof_on_empty_returns_zero() {
    let mut tty = make_tty();
    tty.input_byte(0x04);
    assert!(tty.cooked_available());
    let mut buf = [0u8; 16];
    let n = tty.cooked_read(&mut buf);
    assert_eq!(n, 0);
}

#[test]
fn raw_mode_no_icanon() {
    let mut tty = make_tty();
    tty.termios.c_lflag &= !ICANON;
    tty.termios.c_cc[VMIN] = 1;
    feed(&mut tty, b"ab");
    assert!(tty.cooked_available());
    let got = read_all(&mut tty);
    assert_eq!(got, b"ab");
}

#[test]
fn raw_mode_no_echo() {
    let mut tty = make_tty();
    tty.termios.c_lflag &= !ICANON;
    tty.termios.c_lflag &= !ECHO;
    tty.input_byte(b'x');
    assert!(tty.echo_pop().is_none());
}

#[test]
fn icrnl_translates_cr_to_nl() {
    let mut tty = make_tty();
    assert!(tty.termios.c_iflag & ICRNL != 0);
    tty.input_byte(b'\r');
    tty.input_byte(0x04);
    let got = read_all(&mut tty);
    assert_eq!(got, b"\n");
}

#[test]
fn igncr_drops_cr() {
    let mut tty = make_tty();
    tty.termios.c_iflag |= IGNCR;
    tty.termios.c_iflag &= !ICRNL;
    tty.input_byte(b'\r');
    feed(&mut tty, b"x\n");
    let got = read_all(&mut tty);
    assert_eq!(got, b"x\n");
}

#[test]
fn onlcr_expands_newline() {
    let mut tty = make_tty();
    let mut out = Vec::new();
    tty.process_output(b"a\nb", |b| out.push(b));
    assert_eq!(out, b"a\r\nb");
}

#[test]
fn opost_off_no_expansion() {
    let mut tty = make_tty();
    tty.termios.c_oflag &= !OPOST;
    let mut out = Vec::new();
    tty.process_output(b"a\nb", |b| out.push(b));
    assert_eq!(out, b"a\nb");
}

#[test]
fn isig_ctrl_c_raises_int() {
    let mut tty = make_tty();
    let action = tty.input_byte(tty.termios.c_cc[VINTR]);
    assert_eq!(action.signal, Some(TtySignal::Int));
}

#[test]
fn isig_ctrl_backslash_raises_quit() {
    let mut tty = make_tty();
    let action = tty.input_byte(tty.termios.c_cc[VQUIT]);
    assert_eq!(action.signal, Some(TtySignal::Quit));
}

#[test]
fn isig_ctrl_z_raises_tstp() {
    let mut tty = make_tty();
    let action = tty.input_byte(tty.termios.c_cc[VSUSP]);
    assert_eq!(action.signal, Some(TtySignal::Tstp));
}

#[test]
fn isig_ctrl_c_flushes_line_buffer() {
    let mut tty = make_tty();
    feed(&mut tty, b"hello");
    tty.input_byte(0x03);
    feed(&mut tty, b"ok\n");
    let got = read_all(&mut tty);
    assert_eq!(got, b"ok\n");
}

#[test]
fn isig_noflsh_keeps_line() {
    let mut tty = make_tty();
    tty.termios.c_lflag |= NOFLSH;
    feed(&mut tty, b"hi");
    tty.input_byte(0x03);
    feed(&mut tty, b"\n");
    let got = read_all(&mut tty);
    assert_eq!(got, b"hi\n");
}

#[test]
fn no_signal_when_isig_off() {
    let mut tty = make_tty();
    tty.termios.c_lflag &= !ISIG;
    let action = tty.input_byte(0x03);
    assert_eq!(action.signal, None);
}

#[test]
fn termios_roundtrip_default() {
    let orig = Termios::default_cooked();
    let copy = orig;
    assert_eq!(orig, copy);
}

#[test]
fn winsize_default_values() {
    let ws = Winsize::default();
    assert_eq!(ws.ws_row, 25);
    assert_eq!(ws.ws_col, 80);
}

#[test]
fn winsize_size_is_8() {
    use core::mem::size_of;
    assert_eq!(size_of::<Winsize>(), 8);
}

#[test]
fn termios_size_is_36() {
    use core::mem::size_of;
    assert_eq!(size_of::<Termios>(), 36);
}

#[test]
fn tcgets_tcsets_constants_distinct() {
    assert_ne!(TCGETS, TCSETS);
    assert_ne!(TIOCGWINSZ, TIOCSWINSZ);
    assert_ne!(TIOCGPGRP, TIOCSPGRP);
}

#[test]
fn canonical_wake_on_newline() {
    let mut tty = make_tty();
    let action = tty.input_byte(b'\n');
    assert!(action.wake);
}

#[test]
fn canonical_no_wake_mid_line() {
    let mut tty = make_tty();
    let action = tty.input_byte(b'a');
    assert!(!action.wake);
}

#[test]
fn raw_wake_on_every_byte() {
    let mut tty = make_tty();
    tty.termios.c_lflag &= !ICANON;
    let action = tty.input_byte(b'x');
    assert!(action.wake);
}

#[test]
fn echo_in_canonical_mode() {
    let mut tty = make_tty();
    tty.input_byte(b'a');
    assert_eq!(tty.echo_pop(), Some(b'a'));
    assert_eq!(tty.echo_pop(), None);
}

#[test]
fn echoe_produces_backspace_sequence() {
    let mut tty = make_tty();
    tty.input_byte(b'a');
    tty.echo_pop();
    tty.input_byte(0x7f);
    let b1 = tty.echo_pop();
    let b2 = tty.echo_pop();
    let b3 = tty.echo_pop();
    assert_eq!((b1, b2, b3), (Some(0x08), Some(b' '), Some(0x08)));
}

#[test]
fn cooked_not_available_mid_line() {
    let mut tty = make_tty();
    feed(&mut tty, b"hello");
    assert!(!tty.cooked_available());
}

#[test]
fn cooked_available_after_newline() {
    let mut tty = make_tty();
    feed(&mut tty, b"hello\n");
    assert!(tty.cooked_available());
}
