pub const ROOT_UID: u32 = 0;
pub const DEFAULT_UMASK: u16 = 0o022;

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
}

pub fn apply_umask(mode: u16, umask: u16) -> u16 {
    mode & !umask
}
