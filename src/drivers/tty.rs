use core::mem::size_of;

pub const NCCS: usize = 19;

pub const VINTR: usize = 0;
pub const VQUIT: usize = 1;
pub const VERASE: usize = 2;
pub const VKILL: usize = 3;
pub const VEOF: usize = 4;
pub const VTIME: usize = 5;
pub const VMIN: usize = 6;
pub const VSWTC: usize = 7;
pub const VSTART: usize = 8;
pub const VSTOP: usize = 9;
pub const VSUSP: usize = 10;
pub const VEOL: usize = 11;
pub const VREPRINT: usize = 12;
pub const VDISCARD: usize = 13;
pub const VWERASE: usize = 14;
pub const VLNEXT: usize = 15;
pub const VEOL2: usize = 16;

pub const ICRNL: u32 = 0o400;
pub const IGNCR: u32 = 0o200;
pub const IXON: u32 = 0o2000;

pub const OPOST: u32 = 0o1;
pub const ONLCR: u32 = 0o4;

pub const ECHO: u32 = 0o10;
pub const ECHOE: u32 = 0o20;
pub const ECHOK: u32 = 0o40;
pub const ICANON: u32 = 0o2;
pub const ISIG: u32 = 0o1;
pub const NOFLSH: u32 = 0o200;
pub const IEXTEN: u32 = 0o100000;

pub const TCGETS: u32 = 0x5401;
pub const TCSETS: u32 = 0x5402;
pub const TCSETSW: u32 = 0x5403;
pub const TCSETSF: u32 = 0x5404;
pub const TIOCGPGRP: u32 = 0x540F;
pub const TIOCSPGRP: u32 = 0x5410;
pub const TIOCGWINSZ: u32 = 0x5413;
pub const TIOCSWINSZ: u32 = 0x5414;

#[repr(C, packed)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Termios {
    pub c_iflag: u32,
    pub c_oflag: u32,
    pub c_cflag: u32,
    pub c_lflag: u32,
    pub c_line: u8,
    pub c_cc: [u8; NCCS],
}

const _: () = assert!(size_of::<Termios>() == 36);

impl Termios {
    pub const fn default_cooked() -> Self {
        let mut cc = [0u8; NCCS];
        cc[VINTR] = 0x03;
        cc[VQUIT] = 0x1c;
        cc[VERASE] = 0x7f;
        cc[VKILL] = 0x15;
        cc[VEOF] = 0x04;
        cc[VTIME] = 0;
        cc[VMIN] = 1;
        cc[VSUSP] = 0x1a;
        Self {
            c_iflag: ICRNL,
            c_oflag: OPOST | ONLCR,
            c_cflag: 0,
            c_lflag: ICANON | ECHO | ECHOE | ECHOK | ISIG | IEXTEN,
            c_line: 0,
            c_cc: cc,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Winsize {
    pub ws_row: u16,
    pub ws_col: u16,
    pub ws_xpixel: u16,
    pub ws_ypixel: u16,
}

const _: () = assert!(size_of::<Winsize>() == 8);

impl Winsize {
    pub const fn default() -> Self {
        Self {
            ws_row: 25,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TtySignal {
    Int,
    Quit,
    Tstp,
}

pub struct TtyInputAction {
    pub signal: Option<TtySignal>,
    pub wake: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookedOutcome {
    Data(usize),
    Eof,
    Empty,
}

pub const LINE_CAPACITY: usize = 256;
pub const COOKED_CAPACITY: usize = 4096;
pub const ECHO_CAPACITY: usize = 768;

pub struct TtyState {
    pub termios: Termios,
    pub winsize: Winsize,
    line_buf: [u8; LINE_CAPACITY],
    line_len: usize,
    cooked: [u8; COOKED_CAPACITY],
    cooked_head: usize,
    cooked_tail: usize,
    cooked_len: usize,
    echo_buf: [u8; ECHO_CAPACITY],
    echo_head: usize,
    echo_tail: usize,
    echo_len: usize,
}

impl TtyState {
    pub const fn new() -> Self {
        Self {
            termios: Termios::default_cooked(),
            winsize: Winsize::default(),
            line_buf: [0u8; LINE_CAPACITY],
            line_len: 0,
            cooked: [0u8; COOKED_CAPACITY],
            cooked_head: 0,
            cooked_tail: 0,
            cooked_len: 0,
            echo_buf: [0u8; ECHO_CAPACITY],
            echo_head: 0,
            echo_tail: 0,
            echo_len: 0,
        }
    }

    fn echo_push(&mut self, byte: u8) {
        if self.echo_len < ECHO_CAPACITY {
            self.echo_buf[self.echo_tail] = byte;
            self.echo_tail = (self.echo_tail + 1) % ECHO_CAPACITY;
            self.echo_len += 1;
        }
    }

    pub fn echo_pop(&mut self) -> Option<u8> {
        if self.echo_len == 0 {
            return None;
        }
        let b = self.echo_buf[self.echo_head];
        self.echo_head = (self.echo_head + 1) % ECHO_CAPACITY;
        self.echo_len -= 1;
        Some(b)
    }

    fn cooked_push(&mut self, byte: u8) -> bool {
        if self.cooked_len >= COOKED_CAPACITY {
            return false;
        }
        self.cooked[self.cooked_tail] = byte;
        self.cooked_tail = (self.cooked_tail + 1) % COOKED_CAPACITY;
        self.cooked_len += 1;
        true
    }

    pub fn cooked_read(&mut self, buf: &mut [u8]) -> usize {
        match self.cooked_read_outcome(buf) {
            CookedOutcome::Data(n) => n,
            CookedOutcome::Eof | CookedOutcome::Empty => 0,
        }
    }

    pub fn cooked_read_outcome(&mut self, buf: &mut [u8]) -> CookedOutcome {
        if self.cooked_len == 0 || buf.is_empty() {
            return CookedOutcome::Empty;
        }
        let lflag = self.termios.c_lflag;
        if lflag & ICANON != 0 {
            self.canonical_read_outcome(buf)
        } else {
            let n = self.raw_read(buf);
            if n == 0 { CookedOutcome::Empty } else { CookedOutcome::Data(n) }
        }
    }

    fn canonical_read_outcome(&mut self, buf: &mut [u8]) -> CookedOutcome {
        let mut count = 0;
        while count < buf.len() && self.cooked_len > 0 {
            let byte = self.cooked[self.cooked_head];
            self.cooked_head = (self.cooked_head + 1) % COOKED_CAPACITY;
            self.cooked_len -= 1;
            if byte == 0xFF {
                return if count == 0 { CookedOutcome::Eof } else { CookedOutcome::Data(count) };
            }
            buf[count] = byte;
            count += 1;
            if byte == b'\n' {
                break;
            }
        }
        if count == buf.len() && self.cooked_len > 0 && self.cooked[self.cooked_head] == 0xFF {
            self.cooked_head = (self.cooked_head + 1) % COOKED_CAPACITY;
            self.cooked_len -= 1;
        }
        if count == 0 { CookedOutcome::Empty } else { CookedOutcome::Data(count) }
    }

    fn raw_read(&mut self, buf: &mut [u8]) -> usize {
        let n = buf.len().min(self.cooked_len);
        for b in buf.iter_mut().take(n) {
            *b = self.cooked[self.cooked_head];
            self.cooked_head = (self.cooked_head + 1) % COOKED_CAPACITY;
            self.cooked_len -= 1;
        }
        n
    }

    pub fn cooked_available(&self) -> bool {
        if self.cooked_len == 0 {
            return false;
        }
        let lflag = self.termios.c_lflag;
        if lflag & ICANON == 0 {
            let min = self.termios.c_cc[VMIN] as usize;
            return self.cooked_len >= min.max(1);
        }
        let mut pos = self.cooked_head;
        let mut seen = 0;
        while seen < self.cooked_len {
            let b = self.cooked[pos];
            pos = (pos + 1) % COOKED_CAPACITY;
            seen += 1;
            if b == b'\n' || b == 0xFF {
                return true;
            }
        }
        false
    }

    fn commit_line(&mut self, include_lf: bool) {
        for i in 0..self.line_len {
            let _ = self.cooked_push(self.line_buf[i]);
        }
        if include_lf {
            let _ = self.cooked_push(b'\n');
        }
        self.line_len = 0;
    }

    fn flush_line(&mut self) {
        if self.termios.c_lflag & ECHOK != 0 && self.termios.c_lflag & ECHO != 0 {
            for _ in 0..self.line_len {
                self.echo_push(0x08);
                self.echo_push(b' ');
                self.echo_push(0x08);
            }
        }
        self.line_len = 0;
    }

    pub fn input_byte(&mut self, byte: u8) -> TtyInputAction {
        let lflag = self.termios.c_lflag;
        let iflag = self.termios.c_iflag;
        let cc = self.termios.c_cc;

        if lflag & ISIG != 0 {
            if byte == cc[VINTR] {
                if lflag & NOFLSH == 0 {
                    self.line_len = 0;
                }
                return TtyInputAction {
                    signal: Some(TtySignal::Int),
                    wake: false,
                };
            }
            if byte == cc[VQUIT] {
                if lflag & NOFLSH == 0 {
                    self.line_len = 0;
                }
                return TtyInputAction {
                    signal: Some(TtySignal::Quit),
                    wake: false,
                };
            }
            if byte == cc[VSUSP] {
                if lflag & NOFLSH == 0 {
                    self.line_len = 0;
                }
                return TtyInputAction {
                    signal: Some(TtySignal::Tstp),
                    wake: false,
                };
            }
        }

        let byte = if iflag & IGNCR != 0 && byte == b'\r' {
            return TtyInputAction {
                signal: None,
                wake: false,
            };
        } else if iflag & ICRNL != 0 && byte == b'\r' {
            b'\n'
        } else {
            byte
        };

        if lflag & ICANON != 0 {
            if byte == cc[VERASE] || byte == 0x08 {
                if self.line_len > 0 {
                    self.line_len -= 1;
                    if lflag & ECHO != 0 && lflag & ECHOE != 0 {
                        self.echo_push(0x08);
                        self.echo_push(b' ');
                        self.echo_push(0x08);
                    }
                }
                return TtyInputAction {
                    signal: None,
                    wake: false,
                };
            }
            if byte == cc[VKILL] {
                self.flush_line();
                return TtyInputAction {
                    signal: None,
                    wake: false,
                };
            }
            if byte == cc[VEOF] {
                if self.line_len > 0 {
                    self.commit_line(false);
                    let _ = self.cooked_push(0xFF);
                } else {
                    let _ = self.cooked_push(0xFF);
                }
                return TtyInputAction {
                    signal: None,
                    wake: true,
                };
            }
            if byte == b'\n' {
                if lflag & ECHO != 0 {
                    self.echo_push(b'\n');
                }
                self.commit_line(true);
                return TtyInputAction {
                    signal: None,
                    wake: true,
                };
            }
            if self.line_len < LINE_CAPACITY {
                self.line_buf[self.line_len] = byte;
                self.line_len += 1;
                if lflag & ECHO != 0 {
                    self.echo_push(byte);
                }
            }
            TtyInputAction {
                signal: None,
                wake: false,
            }
        } else {
            if lflag & ECHO != 0 {
                self.echo_push(byte);
            }
            let _ = self.cooked_push(byte);
            TtyInputAction {
                signal: None,
                wake: true,
            }
        }
    }

    pub fn process_output<F: FnMut(u8)>(&self, bytes: &[u8], mut sink: F) {
        let oflag = self.termios.c_oflag;
        if oflag & OPOST == 0 || oflag & ONLCR == 0 {
            for &b in bytes {
                sink(b);
            }
        } else {
            for &b in bytes {
                if b == b'\n' {
                    sink(b'\r');
                }
                sink(b);
            }
        }
    }
}
