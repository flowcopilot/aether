//! Files that hold private keys.

use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};

/// Why a 32-byte key file could not be loaded or created. Each caller maps
/// these to its own error.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum KeyFileError {
    /// The file exists but cannot be opened, for example because it is a
    /// symbolic link.
    Unreadable,
    /// The file does not hold exactly 32 bytes.
    WrongSize,
    /// Reading, writing, restricting or generating the key failed.
    Io,
}

/// Loads the 32-byte key at `path`, or creates it owner-only with
/// `generate`. A symbolic link is refused. When another process creates the
/// file first, this loads that key instead of overwriting it.
pub fn load_or_create(
    path: &Path,
    mut generate: impl FnMut() -> io::Result<[u8; 32]>,
) -> Result<[u8; 32], KeyFileError> {
    match open_existing(path) {
        Ok(file) => return read_key(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(KeyFileError::Unreadable),
    }
    let key = generate().map_err(|_| KeyFileError::Io)?;
    let temporary = stage(path, &key).map_err(|_| KeyFileError::Io)?;
    match temporary.persist_noclobber(path) {
        Ok(_) => Ok(key),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            read_key(open_existing(path).map_err(|_| KeyFileError::Unreadable)?)
        }
        Err(_) => Err(KeyFileError::Io),
    }
}

fn read_key(mut file: fs::File) -> Result<[u8; 32], KeyFileError> {
    set_owner_only(&file).map_err(|_| KeyFileError::Io)?;
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(33)
        .read_to_end(&mut bytes)
        .map_err(|_| KeyFileError::Io)?;
    bytes.try_into().map_err(|_| KeyFileError::WrongSize)
}

#[cfg(unix)]
fn open_existing(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path)
}

#[cfg(not(unix))]
fn open_existing(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new().read(true).open(path)
}

#[cfg(unix)]
fn set_owner_only(file: &fs::File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn set_owner_only(_file: &fs::File) -> io::Result<()> {
    Ok(())
}

/// Replaces `path` with `bytes`, readable by the owner only from the moment
/// the file exists. The bytes go to a new sibling file created with mode
/// `0600`, which is then renamed over `path`. A write followed by `chmod`
/// would leave the key readable under the umask until the `chmod`.
pub fn write_owner_only(path: &Path, bytes: &[u8]) -> io::Result<()> {
    stage(path, bytes)?.persist(path).map(drop).map_err(|error| error.error)
}

fn stage(path: &Path, bytes: &[u8]) -> io::Result<tempfile::NamedTempFile> {
    let directory =
        path.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    set_owner_only(file.as_file())?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

/// Loads the DER certificate `cert_name` and the PKCS#8 DER key `key_name`
/// from `dir`. When one of the two files does not exist, this makes a new
/// self-signed certificate for `sans` and writes both files; the key is
/// readable by the owner only. Returns `(certificate, key)`.
pub fn self_signed_cert(
    dir: &Path,
    cert_name: &str,
    key_name: &str,
    sans: &[&str],
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    fs::create_dir_all(dir)?;
    let certificate_path = dir.join(cert_name);
    let key_path = dir.join(key_name);
    // Keep a permanent lock inode for every certificate pair. A second
    // process must not observe a pair halfway through creation.
    let lock_path = dir.join(format!(".{key_name}.lock"));
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let lock = options.open(lock_path)?;
    lock.lock()?;
    let key = match open_existing(&key_path) {
        Ok(mut file) => {
            set_owner_only(&file)?;
            let mut key = Vec::new();
            file.read_to_end(&mut key)?;
            match open_existing(&certificate_path) {
                Ok(mut file) => {
                    let mut certificate = Vec::new();
                    file.read_to_end(&mut certificate)?;
                    return Ok((certificate, key));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            if let Ok(key) = rcgen::KeyPair::try_from(key.as_slice()) {
                key
            } else {
                let key = rcgen::KeyPair::generate().map_err(io::Error::other)?;
                write_owner_only(&key_path, &key.serialize_der())?;
                key
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match fs::remove_file(&certificate_path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let key = rcgen::KeyPair::generate().map_err(io::Error::other)?;
            write_owner_only(&key_path, &key.serialize_der())?;
            key
        }
        Err(error) => return Err(error),
    };
    let params = rcgen::CertificateParams::new(
        sans.iter().map(|&san| san.to_owned()).collect::<Vec<_>>(),
    )
    .map_err(io::Error::other)?;
    let certificate = params.self_signed(&key).map_err(io::Error::other)?;
    let certificate_bytes = certificate.der().to_vec();
    // The certificate is public. Replacing it by rename does not follow links.
    let file = stage(&certificate_path, &certificate_bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.as_file().set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    file.persist(&certificate_path).map_err(|error| error.error)?;
    Ok((certificate_bytes, key.serialize_der()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{KeyFileError, load_or_create, write_owner_only};

    #[cfg(unix)]
    fn mode(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;

        fs::metadata(path).expect("file must exist").permissions().mode() & 0o777
    }

    #[test]
    fn creates_a_key_once_and_loads_it_after() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = directory.path().join("key");
        let created = load_or_create(&path, || Ok([7; 32])).expect("key must create");
        assert_eq!(created, [7; 32]);
        #[cfg(unix)]
        assert_eq!(mode(&path), 0o600);
        let loaded = load_or_create(&path, || Ok([9; 32])).expect("key must load");
        assert_eq!(loaded, [7; 32]);
    }

    #[test]
    fn concurrent_creators_read_the_same_complete_key() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = directory.path().join("key");
        let ready = std::sync::Barrier::new(2);
        let create = |value| {
            load_or_create(&path, || {
                ready.wait();
                Ok([value; 32])
            })
            .expect("key must load")
        };
        let (one, two) = std::thread::scope(|scope| {
            let one = scope.spawn(|| create(1));
            let two = scope.spawn(|| create(2));
            (one.join().expect("first creator"), two.join().expect("second creator"))
        });
        assert_eq!(one, two);
        assert_eq!(fs::read(path).expect("key must exist"), one);
    }

    #[test]
    fn refuses_a_key_of_the_wrong_size() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = directory.path().join("key");
        fs::write(&path, [1; 31]).expect("short key must write");
        assert_eq!(load_or_create(&path, || Ok([7; 32])), Err(KeyFileError::WrongSize));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symbolic_link() {
        let directory = tempfile::tempdir().expect("directory must create");
        let target = directory.path().join("target");
        fs::write(&target, [1; 32]).expect("target must write");
        let path = directory.path().join("key");
        std::os::unix::fs::symlink(&target, &path).expect("link must create");
        assert_eq!(
            load_or_create(&path, || Ok([7; 32])),
            Err(KeyFileError::Unreadable)
        );
    }

    #[test]
    fn replaces_a_readable_key_without_using_a_fixed_temporary_file() {
        let directory = tempfile::tempdir().expect("directory must create");
        let path = directory.path().join("key.der");
        fs::write(&path, b"old").expect("old key must write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            fs::set_permissions(&path, fs::Permissions::from_mode(0o644))
                .expect("old key mode must set");
        }
        fs::write(directory.path().join("key.der.tmp"), b"stale")
            .expect("stale file must write");
        write_owner_only(&path, b"new").expect("key must replace");
        assert_eq!(fs::read(&path).expect("key must read"), b"new");
        #[cfg(unix)]
        assert_eq!(mode(&path), 0o600);
        assert_eq!(
            fs::read(directory.path().join("key.der.tmp")).expect("unrelated file"),
            b"stale"
        );
    }
}
