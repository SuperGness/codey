use crate::{ExtensionService, fsutil, skills, transaction};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

// 目录必须位于插件的 skills 目录内，不能把插件根或缓存根作为删除目标。
fn removable_files(root: &Path, directory: &Path) -> Result<Vec<PathBuf>> {
    fsutil::safe_path_under(root, directory)?;
    let relative = directory
        .strip_prefix(root)
        .context("Skill 不属于插件缓存")?;
    let components: Vec<_> = relative.components().collect();
    ensure!(
        components.len() >= 3
            && components[..components.len() - 1]
                .iter()
                .enumerate()
                .any(|(index, component)| index > 0 && component.as_os_str() == "skills"),
        "无法确认独立 Skill 目录，禁止删除插件目录或缓存根"
    );
    let manifest = directory.join("SKILL.md");
    let files = fsutil::walk(directory)?;
    ensure!(files.contains(&manifest), "Skill 文件已消失");
    ensure!(
        !files.iter().any(
            |path| path != &manifest && path.file_name().is_some_and(|name| name == "SKILL.md")
        ),
        "目录包含其他独立 Skill，无法安全删除"
    );
    let mut checked_dirs = std::collections::BTreeSet::from([directory.to_path_buf()]);
    let Some(root_parent) = directory.parent() else {
        anyhow::bail!("Skill 缓存目录不可写");
    };
    checked_dirs.insert(root_parent.to_path_buf());
    for path in &files {
        let Some(parent) = path.parent() else {
            anyhow::bail!("Skill 缓存目录不可写");
        };
        checked_dirs.insert(parent.to_path_buf());
    }
    ensure!(
        checked_dirs.iter().all(|dir| fsutil::writable(dir)),
        "Skill 缓存目录不可写"
    );
    Ok(files)
}

// 只删除已经为空的目录；不删除扫描之外的文件，也不向 Skill 的父目录递归。
fn clean_empty_dirs(directory: &Path, depth: usize) -> Vec<String> {
    if depth > 20 {
        return vec![format!("目录层级超过清理上限：{}", directory.display())];
    }
    if let Err(error) = fsutil::safe_path(directory) {
        return vec![format!(
            "无法检查待清理目录 {}：{error:#}",
            directory.display()
        )];
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            return vec![format!(
                "无法读取待清理目录 {}：{error}",
                directory.display()
            )];
        }
    };
    let mut warnings = Vec::new();
    for (index, entry) in entries.enumerate() {
        if index >= fsutil::MAX_FILES {
            warnings.push(format!(
                "待清理目录项超过 {} 个，剩余目录未检查：{}",
                fsutil::MAX_FILES,
                directory.display()
            ));
            break;
        }
        match entry {
            Ok(entry) => {
                let path = entry.path();
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => {
                        warnings.extend(clean_empty_dirs(&path, depth + 1));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        warnings.push(format!("无法检查待清理目录项 {}：{error}", path.display()))
                    }
                }
            }
            Err(error) => warnings.push(format!("无法读取待清理目录项：{error}")),
        }
    }
    match fs::remove_dir(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
        Err(error) => warnings.push(format!("无法清理空目录 {}：{error}", directory.display())),
    }
    warnings
}

impl ExtensionService {
    fn skill_cache_inventory(&self) -> Result<Value> {
        self.scan_skill_cache(&mut fsutil::ReadCache::default())
    }

    fn scan_skill_cache(&self, cache: &mut fsutil::ReadCache) -> Result<Value> {
        let root = self.codex_home.join("plugins/cache");
        let mut warnings =
            vec!["插件缓存可能仍被已安装插件引用，删除后插件可能需要重新下载。".to_owned()];
        let mut entries = skills::entries(
            &root,
            "plugin",
            &Default::default(),
            &[],
            &mut warnings,
            cache,
        );
        let mut fingerprints = Vec::new();
        for entry in &mut entries {
            let directory = PathBuf::from(entry["sourcePath"].as_str().unwrap());
            let files = removable_files(&root, &directory);
            entry["canRemove"] = json!(files.is_ok());
            entry["readOnly"] = json!(true);
            entry["canEdit"] = json!(false);
            entry["canToggle"] = json!(false);
            entry["canCheck"] = json!(false);
            entry["enabledKnown"] = json!(false);
            entry["reason"] = json!(match &files {
                Ok(_) => "插件缓存内容仅供查看；删除会移除该 Skill 目录及其资源".to_owned(),
                Err(error) => error.to_string(),
            });
            // 可删除目录的每项资源参与版本检查，防止按过时确认删除变化后的内容。
            let paths = files.unwrap_or_else(|_| vec![directory.join("SKILL.md")]);
            for path in paths {
                let fingerprint = (|| -> Result<Value> {
                    let bytes = cache.read(&path)?;
                    let mode = fsutil::file_mode(&path)?;
                    Ok(json!([path.clone(), bytes.map(fsutil::digest), mode]))
                })();
                match fingerprint {
                    Ok(fingerprint) => fingerprints.push(fingerprint),
                    Err(error) => {
                        entry["canRemove"] = json!(false);
                        entry["reason"] =
                            json!(format!("缓存内容无法完整校验，已暂停删除：{error:#}"));
                        warnings.push(format!(
                            "{} 的缓存内容无法完整校验：{error:#}",
                            path.display()
                        ));
                    }
                }
            }
        }
        entries.sort_by_key(|entry| {
            entry["manifestPath"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        });
        cache.ensure_complete()?;
        let revision = fsutil::digest(&serde_json::to_vec(&json!([root, entries, fingerprints]))?);
        Ok(json!({"revision":revision,"skills":entries,"warnings":warnings}))
    }

    fn read_skill_cache(&self, id: &str, cache: &mut fsutil::ReadCache) -> Result<Value> {
        let inventory = self.scan_skill_cache(cache)?;
        let entry = self.entry(&inventory, id)?;
        let manifest_path = Path::new(entry["manifestPath"].as_str().unwrap());
        // 正文与版本必须来自同一次清单读取。
        let bytes = cache.cached(manifest_path).with_context(|| {
            entry["error"]
                .as_str()
                .unwrap_or("Skill 缓存文件不存在")
                .to_owned()
        })?;
        Ok(
            json!({"id":id,"content":std::str::from_utf8(bytes)?,"revision":inventory["revision"],"readOnly":true}),
        )
    }

    pub(crate) fn dispatch_skill_cache(&self, request: &Value, action: &str) -> Result<Value> {
        if action == "list_skill_cache" {
            return self.skill_cache_inventory();
        }
        let id = Self::required(request, "id")?;
        if action == "read_skill_cache" {
            return self.read_skill_cache(id, &mut fsutil::ReadCache::default());
        }
        ensure!(
            request.get("confirmed").and_then(Value::as_bool) == Some(true),
            "请先确认删除缓存的影响"
        );
        Self::required(request, "revision")?;
        let _locks = transaction::lock(
            &self.data_dir,
            None,
            &[
                self.data_dir.join("extensions.lock"),
                self.codex_home.join("plugins/skill-cache.lock"),
            ],
        )?;
        let inventory = self.skill_cache_inventory()?;
        ensure!(
            request["revision"] == inventory["revision"],
            "缓存已变化，请刷新后重新操作"
        );
        let entry = self.entry(&inventory, id)?;
        ensure!(
            entry["canRemove"] == true,
            "{}",
            entry["reason"].as_str().unwrap_or("此缓存无法安全删除")
        );
        let directory = PathBuf::from(entry["sourcePath"].as_str().unwrap());
        let files = removable_files(&self.codex_home.join("plugins/cache"), &directory)?;
        let changes = files
            .into_iter()
            .map(|path| transaction::Change::new(path, None))
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            self.skill_cache_inventory()?["revision"] == inventory["revision"],
            "缓存在准备删除期间发生变化，请刷新后重试"
        );
        transaction::commit(&self.data_dir, "remove_skill_cache", changes)?;
        let cleanup_warnings = clean_empty_dirs(&directory, 0);
        let mut result = json!({
            "cache": self.skill_cache_inventory()?,
            "message": "已删除所选 Skill 缓存；插件可能需要重新下载相关资源。"
        });
        if !cleanup_warnings.is_empty() {
            result["warnings"] = json!(cleanup_warnings);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_read_uses_the_manifest_bytes_that_were_fingerprinted() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let service = ExtensionService::new(root.clone(), root.join("data"), root.clone());
        let dir = root.join("plugins/cache/vendor/plugin/skills/demo");
        fs::create_dir_all(&dir).unwrap();
        let manifest = dir.join("SKILL.md");
        let original = "---\nname: demo\ndescription: test\n---\noriginal";
        fs::write(&manifest, original).unwrap();
        let mut cache = fsutil::ReadCache::default();
        let inventory = service.scan_skill_cache(&mut cache).unwrap();
        let modified = fs::metadata(&manifest).unwrap().modified().unwrap();
        fs::write(&manifest, original.replace("original", "modified")).unwrap();
        fs::File::options()
            .write(true)
            .open(&manifest)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let read = service
            .read_skill_cache(&skills::id(&manifest), &mut cache)
            .unwrap();
        assert_eq!(read["content"], original);
        assert_eq!(read["revision"], inventory["revision"]);
        assert_ne!(
            service.skill_cache_inventory().unwrap()["revision"],
            read["revision"]
        );
    }

    #[test]
    fn empty_cache_directory_cleanup_reports_unexpected_filesystem_errors() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("not-a-directory");
        fs::write(&file, b"content").unwrap();
        let warnings = clean_empty_dirs(&file, 0);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("无法读取待清理目录"), "{warnings:?}");
    }
}
