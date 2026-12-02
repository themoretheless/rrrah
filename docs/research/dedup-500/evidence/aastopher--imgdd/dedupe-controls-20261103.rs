use std::{collections::HashMap,path::PathBuf,fs};
type Error=Box<dyn std::error::Error>;
pub fn find_duplicates(
    hash_paths: &[(u64, PathBuf)],
    remove: bool,
) -> Result<HashMap<u64, Vec<PathBuf>>, Error> {
    let mut duplicates_map: HashMap<u64, Vec<PathBuf>> = HashMap::new();

    for window in hash_paths.windows(2) {
        if let [(hash1, path1), (hash2, path2)] = window {
            if hash1 == hash2 {
                duplicates_map
                    .entry(*hash1)
                    .or_insert_with(Vec::new)
                    .extend(vec![path1.clone(), path2.clone()]);
            }
        }
    }

    if remove {
        for paths in duplicates_map.values() {
            for path in paths.iter().skip(1) {
                if let Err(e) = fs::remove_file(path) {
                    eprintln!("Failed to remove file {}: {}", path.display(), e);
                }
            }
        }
    }

    Ok(duplicates_map)
}

fn main(){
let p=|s:&str| PathBuf::from(s);
let triple=find_duplicates(&[(7,p("a")),(7,p("b")),(7,p("c"))],false).unwrap();
println!("triple={:?}",triple.get(&7).unwrap());
assert_eq!(triple[&7],vec![p("a"),p("b"),p("b"),p("c")]);
let unsorted=find_duplicates(&[(1,p("a")),(2,p("b")),(1,p("c"))],false).unwrap();
println!("unsorted_groups={}",unsorted.len());assert!(unsorted.is_empty());
let collision=find_duplicates(&[(9,p("different-content-a")),(9,p("different-content-b"))],false).unwrap();
println!("same_numeric_hash_group={:?}",collision[&9]);assert_eq!(collision[&9].len(),2);
}
