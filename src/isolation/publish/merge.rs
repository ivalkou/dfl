use super::*;

pub(super) struct Conflict {
    pub name: String,
    pub base: Option<Entry>,
    pub ours: Option<Entry>,
    pub theirs: Option<Entry>,
}

fn retain(run: &Path, plan: &mut BTreeMap<String, Vec<u8>>, bytes: Vec<u8>) -> Result<String> {
    let hash = git::id(repo(run, &["hash-object", "-w", "--stdin"], &bytes)?)?;
    plan.insert(hash.clone(), bytes);
    Ok(hash)
}

// Use Git's line merge without invoking user-defined merge drivers or filters.
fn text(run: &Path, ours: &[u8], base: Option<&[u8]>, theirs: &[u8]) -> Result<(Vec<u8>, bool)> {
    // For add/add, a synthetic empty base makes Git treat an empty addition
    // as unchanged. Keep both additions visible, including the empty side.
    if base.is_none() && ours.is_empty() != theirs.is_empty() {
        let mut bytes = b"<<<<<<< ours\n".to_vec();
        for (side, marker) in [(ours, "=======\n"), (theirs, ">>>>>>> theirs\n")] {
            bytes.extend_from_slice(side);
            if !bytes.ends_with(b"\n") {
                bytes.push(b'\n');
            }
            bytes.extend_from_slice(marker.as_bytes());
        }
        return Ok((bytes, true));
    }
    let dir = temporary(run);
    private_dir(&dir)?;
    let result = (|| {
        create(&dir.join("ours"), ours)?;
        create(&dir.join("base"), base.unwrap_or_default())?;
        create(&dir.join("theirs"), theirs)?;
        let out = git(&store(run))
            .args([
                "merge-file",
                "-p",
                "-L",
                "ours",
                "-L",
                "base",
                "-L",
                "theirs",
                "--",
            ])
            .arg(dir.join("ours"))
            .arg(dir.join("base"))
            .arg(dir.join("theirs"))
            .output()
            .map_err(error)?;
        match out.status.code() {
            Some(0..=127) => Ok((out.stdout, !out.status.success())),
            _ => Err(error(format!(
                "Git merge-file failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))),
        }
    })();
    fs::remove_dir_all(dir).map_err(error)?;
    result
}

impl Conflict {
    fn merge(
        &self,
        run: &Path,
        data: &mut BTreeMap<String, Vec<u8>>,
    ) -> Result<(Option<Entry>, bool)> {
        let (Some(ours), Some(theirs)) = (&self.ours, &self.theirs) else {
            // Delete/modify leaves the modified version in the worktree.
            return Ok((self.ours.clone().or_else(|| self.theirs.clone()), true));
        };
        let mut merged = ours.clone();
        let base = self.base.as_ref();
        let mut conflict = false;
        if ours.mode != theirs.mode {
            if base.is_some_and(|b| b.mode == ours.mode) {
                merged.mode.clone_from(&theirs.mode);
            } else if base.is_none() {
                conflict = true;
            }
        }
        if base.is_some_and(|b| b.hash == ours.hash) {
            merged.hash.clone_from(&theirs.hash);
        } else if ours.hash != theirs.hash && !base.is_some_and(|b| b.hash == theirs.hash) {
            let local = &data[&ours.hash];
            let original = base.map(|b| data[&b.hash].as_slice());
            let isolated = &data[&theirs.hash];
            if local.contains(&0)
                || isolated.contains(&0)
                || original.is_some_and(|b| b.contains(&0))
            {
                return Ok((self.ours.clone(), true));
            }
            let (bytes, overlaps) = text(run, local, original, isolated)?;
            merged.hash = retain(run, data, bytes)?;
            conflict |= overlaps || base.is_none();
        }
        Ok((Some(merged), conflict))
    }
}

pub(super) fn reconcile(
    run: &Path,
    dest: &Path,
    c: &mut Change,
    data: &mut BTreeMap<String, Vec<u8>>,
) -> Result<Option<Conflict>> {
    let ours = match fs::symlink_metadata(dest) {
        Ok(meta) if meta.is_file() => Some(Entry {
            mode: mode(&meta).into(),
            hash: retain(run, data, fs::read(dest).map_err(error)?)?,
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        _ => return Err(conflict(&c.name)),
    };
    let sides = Conflict {
        name: c.name.clone(),
        base: c.old.take(),
        ours,
        theirs: c.new.take(),
    };
    let (merged, unresolved) = sides.merge(run, data)?;
    c.old.clone_from(&sides.ours);
    c.new = merged;
    Ok(unresolved.then_some(sides))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_add_add_marks_text_on_either_side() {
        assert_eq!(
            text(Path::new(""), b"", None, b"new").unwrap(),
            (
                b"<<<<<<< ours\n=======\nnew\n>>>>>>> theirs\n".to_vec(),
                true
            )
        );
        assert_eq!(
            text(Path::new(""), b"local\n", None, b"").unwrap(),
            (
                b"<<<<<<< ours\nlocal\n=======\n>>>>>>> theirs\n".to_vec(),
                true
            )
        );
    }

    #[test]
    fn empty_add_add_keeps_ours_for_binary_content() {
        let sides = Conflict {
            name: "data".into(),
            base: None,
            ours: Some(Entry {
                mode: "100644".into(),
                hash: "ours".into(),
            }),
            theirs: Some(Entry {
                mode: "100755".into(),
                hash: "theirs".into(),
            }),
        };
        for (ours, theirs) in [(vec![], vec![0]), (vec![0], vec![])] {
            let mut data = BTreeMap::from([("ours".into(), ours), ("theirs".into(), theirs)]);
            let (merged, conflict) = sides.merge(Path::new(""), &mut data).unwrap();
            assert!(conflict);
            assert!(merged == sides.ours);
        }
    }
}
