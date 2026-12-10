pub const ROOT_UID: u32 = 0;
pub const DEFAULT_UMASK: u16 = 0o022;

pub const MAY_EXEC: u8 = 1;
pub const MAY_WRITE: u8 = 2;
pub const MAY_READ: u8 = 4;

pub const S_ISUID: u16 = 0o4000;
pub const S_ISGID: u16 = 0o2000;
pub const S_ISVTX: u16 = 0o1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredError {
    PermissionDenied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Credentials {
    pub uid: u32,
    pub euid: u32,
    pub gid: u32,
    pub egid: u32,
    pub suid: u32,
    pub sgid: u32,
}

impl Credentials {
    pub const fn root() -> Self {
        Self {
            uid: ROOT_UID,
            euid: ROOT_UID,
            gid: ROOT_UID,
            egid: ROOT_UID,
            suid: ROOT_UID,
            sgid: ROOT_UID,
        }
    }

    pub const fn is_privileged(&self) -> bool {
        self.euid == ROOT_UID
    }

    pub fn setuid(&mut self, new_uid: u32) -> Result<(), CredError> {
        if self.is_privileged() {
            self.uid = new_uid;
            self.euid = new_uid;
            self.suid = new_uid;
            Ok(())
        } else if new_uid == self.uid || new_uid == self.suid {
            self.euid = new_uid;
            Ok(())
        } else {
            Err(CredError::PermissionDenied)
        }
    }

    pub fn setgid(&mut self, new_gid: u32) -> Result<(), CredError> {
        if self.is_privileged() {
            self.gid = new_gid;
            self.egid = new_gid;
            self.sgid = new_gid;
            Ok(())
        } else if new_gid == self.gid || new_gid == self.sgid {
            self.egid = new_gid;
            Ok(())
        } else {
            Err(CredError::PermissionDenied)
        }
    }

    pub fn setreuid(&mut self, ruid: i64, euid: i64) -> Result<(), CredError> {
        let old_ruid = self.uid;
        if !self.is_privileged() {
            if ruid != -1 && ruid as u32 != self.uid && ruid as u32 != self.euid {
                return Err(CredError::PermissionDenied);
            }
            if euid != -1
                && euid as u32 != self.uid
                && euid as u32 != self.euid
                && euid as u32 != self.suid
            {
                return Err(CredError::PermissionDenied);
            }
        }
        if ruid != -1 {
            self.uid = ruid as u32;
        }
        if euid != -1 {
            self.euid = euid as u32;
        }
        if ruid != -1 || (euid != -1 && euid as u32 != old_ruid) {
            self.suid = self.euid;
        }
        Ok(())
    }

    pub fn setregid(&mut self, rgid: i64, egid: i64) -> Result<(), CredError> {
        let old_rgid = self.gid;
        if !self.is_privileged() {
            if rgid != -1 && rgid as u32 != self.gid && rgid as u32 != self.egid {
                return Err(CredError::PermissionDenied);
            }
            if egid != -1
                && egid as u32 != self.gid
                && egid as u32 != self.egid
                && egid as u32 != self.sgid
            {
                return Err(CredError::PermissionDenied);
            }
        }
        if rgid != -1 {
            self.gid = rgid as u32;
        }
        if egid != -1 {
            self.egid = egid as u32;
        }
        if rgid != -1 || (egid != -1 && egid as u32 != old_rgid) {
            self.sgid = self.egid;
        }
        Ok(())
    }

    pub fn check_access(
        &self,
        mode: u16,
        owner_uid: u32,
        owner_gid: u32,
        mask: u8,
        use_real_ids: bool,
    ) -> bool {
        if mask == 0 {
            return true;
        }
        let (actor_uid, actor_gid) = if use_real_ids {
            (self.uid, self.gid)
        } else {
            (self.euid, self.egid)
        };
        if actor_uid == ROOT_UID {
            if mask & MAY_EXEC != 0 && mode & 0o111 == 0 {
                return false;
            }
            return true;
        }
        let perm = if actor_uid == owner_uid {
            (mode >> 6) & 0o7
        } else if actor_gid == owner_gid {
            (mode >> 3) & 0o7
        } else {
            mode & 0o7
        };
        (perm as u8 & mask) == mask
    }

    pub fn can_delete_in_sticky_dir(&self, dir_mode: u16, dir_uid: u32, entry_uid: u32) -> bool {
        if dir_mode & S_ISVTX == 0 {
            return true;
        }
        self.euid == ROOT_UID || self.euid == dir_uid || self.euid == entry_uid
    }

    pub fn apply_exec_bits(&mut self, mode: u16, owner_uid: u32, owner_gid: u32) {
        if mode & S_ISUID != 0 {
            self.euid = owner_uid;
            self.suid = owner_uid;
        }
        if mode & S_ISGID != 0 && mode & 0o010 != 0 {
            self.egid = owner_gid;
            self.sgid = owner_gid;
        }
    }

    pub fn can_chmod(&self, owner_uid: u32) -> bool {
        self.euid == ROOT_UID || self.euid == owner_uid
    }

    pub fn sanitize_chmod_mode(&self, new_mode: u16, owner_gid: u32) -> u16 {
        let mut mode = new_mode & 0o7777;
        if self.euid != ROOT_UID && self.egid != owner_gid {
            mode &= !S_ISGID;
        }
        mode
    }

    pub fn can_chown(
        &self,
        owner_uid: u32,
        owner_gid: u32,
        new_uid: Option<u32>,
        new_gid: Option<u32>,
    ) -> bool {
        if self.euid == ROOT_UID {
            return true;
        }
        if self.euid != owner_uid {
            return false;
        }
        if let Some(uid) = new_uid {
            if uid != owner_uid {
                return false;
            }
        }
        if let Some(gid) = new_gid {
            if gid != owner_gid && gid != self.egid {
                return false;
            }
        }
        true
    }
}

pub fn apply_umask(mode: u16, umask: u16) -> u16 {
    mode & !umask
}

pub fn sanitize_chown_mode(mode: u16, changed_uid: bool, changed_gid: bool) -> u16 {
    let mut mode = mode;
    if changed_uid || changed_gid {
        mode &= !S_ISUID;
        if mode & 0o010 != 0 {
            mode &= !S_ISGID;
        }
    }
    mode
}
