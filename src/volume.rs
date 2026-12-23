//! Keeps a container from storing the database where the next deployment deletes it.

use std::{fs, path::Path};

/// Fails if the database would be stored in the container itself. The Dockerfile asks for this check.
pub fn check(database: &str) -> Result<(), String> {
    let path = Path::new(database);
    let directory = path.parent().filter(|parent| !parent.as_os_str().is_empty());
    let directory = fs::canonicalize(directory.unwrap_or(Path::new(".")))
        .map_err(|error| format!("the directory of {database} cannot be used: {error}"))?;
    let mounts = fs::read_to_string("/proc/self/mountinfo")
        .map_err(|error| format!("reading the mounted volumes failed: {error}"))?;
    if is_mounted(&mounts, &directory) {
        return Ok(());
    }
    let directory = directory.display();
    Err(format!(
        "no volume is mounted at {directory}, so the next deployment would delete all data.\n\
         Add a volume with the path {directory} to this container and start it again.\n\
         If an older version ran without one, its data may still be in an unnamed volume: \
         do not remove unused containers and volumes before you have looked there."
    ))
}

/// Whether the directory, or one that contains it, is mounted. The root of the container does not count.
fn is_mounted(mounts: &str, directory: &Path) -> bool {
    mounts
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(|point| point.replace("\\040", " "))
        .any(|point| point != "/" && directory.starts_with(point))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTAINER: &str = "\
        600 500 0:80 / / rw,relatime - overlay overlay rw\n\
        601 600 0:83 / /proc rw,nosuid - proc proc rw\n\
        602 600 254:1 /docker/volumes/a/_data /data rw,relatime - ext4 /dev/vda1 rw\n\
        603 600 254:1 /docker/volumes/b/_data /my\\040files rw,relatime - ext4 /dev/vda1 rw\n";

    #[test]
    fn finds_the_volume_of_a_directory() {
        for (directory, expected) in [
            ("/data", true),
            ("/data/inside", true),
            ("/my files", true),
            ("/database", false),
            ("/", false),
        ] {
            assert_eq!(is_mounted(CONTAINER, Path::new(directory)), expected, "{directory}");
        }
    }
}
