//! Public, display-only achievement groups. No cookies, session or profile identifiers.
use super::*;
const PACKS:&str="https://raw.githubusercontent.com/Achievement-Labs/achievement-labs/main/catalog/achievement-packs.json";
const HUBS:&str="https://raw.githubusercontent.com/Achievement-Labs/achievement-labs/main/catalog/achievement-hubs.json";
const MAX:u64=4_000_000;
pub type Groups=HashMap<String,Facts>;
fn parse(raw:&[u8])->R<V>{
    if raw.len() as u64>MAX{return Err("DLC file exceeds 4 MB.".into());}
    serde_json::from_slice(raw.strip_prefix(&[239,187,191]).unwrap_or(raw)).map_err(|_|"Invalid DLC file.".into())
}
fn check(doc:&V)->R<Groups>{
    let titles=doc["titles"].as_array().filter(|v| doc["schemaVersion"]==1&&!v.is_empty()&&v.len()<=10_000).ok_or("Unsupported DLC catalogue.")?;
    let mut groups=HashMap::new();
    for row in titles{
        let (id,values)=extract(row).ok_or("Invalid DLC entry. Keeping the last good data.")?;
        if groups.insert(id,values).is_some(){return Err("Duplicate DLC game. Keeping the last good data.".into())}
    }
    Ok(groups)
}
fn merge(both:&[V])->R<Groups>{
    if both.len()!=2{return Err("Both DLC and hub metadata are required.".into())}
    let mut g=check(&both[0])?;
    g.extend(check(&both[1])?);
    Ok(g)
}
fn path()->PathBuf {local().join("Achievement Labs Native").join("dlc-display-v1.json")}
fn save(dest:&Path,packs:&[u8],hubs:&[u8])->R<Groups>{
    let docs=[parse(packs)?,parse(hubs)?];
    let groups=merge(&docs)?;
    let bytes=serde_json::to_vec(&docs).map_err(err)?;
    if bytes.len()>8_000_000{return Err("DLC cache too large.".into())}
    if let Some(dir)=dest.parent(){fs::create_dir_all(dir).map_err(err)?;}
    verified::atomic_save(dest,&bytes)?;
    Ok(groups)
}
pub fn cached()->Option<Groups>{merge(file(&path()).ok()?.as_array()?).ok()}
pub fn due()->bool{
    path().metadata().and_then(|m|m.modified()).ok().and_then(|t|t.elapsed().ok()).is_none_or(|d|d.as_secs()>=86400)
}
pub fn apply(groups:Groups)->String{
    let n=groups.len();
    GROUPS.with(|h|*h.borrow_mut()=groups);
    format!("DLC and hubs · {n} games loaded")
}
pub fn get()->R<Groups>{
    if cfg!(test)||std::env::var_os("LABS_OFFLINE_CHECK").is_some(){return Err("Downloads disabled in offline tests.".into())}
    let client=catalog_client()?;
    let stop=Default::default();
    let packs=fetch_catalog_file(&client,PACKS,MAX,&stop)?;
    let hubs=fetch_catalog_file(&client,HUBS,MAX,&stop)?;
    save(&path(),&packs,&hubs)
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn original_local_groups_when_supplied(){
        let Some(dir)=std::env::var_os("LABS_DLC_FIXTURES").map(PathBuf::from) else {return};
        let docs=["achievement-packs.json","achievement-hubs.json"].map(|f|
            parse(&fs::read(dir.join(f)).unwrap()).unwrap());
        let loaded=merge(&docs).unwrap();
        let ids:HashSet<_>=docs.iter().flat_map(|d| d["titles"].as_array().unwrap()).map(|r|numeric(&r["titleId"]).unwrap()).collect();
        assert!(ids.len()>=1323);
        assert_eq!(loaded.len(),ids.len());
        assert!(ids.iter().all(|id|loaded.contains_key(id)));
    }
    #[test]
    fn both_documents_required_and_bad_input_preserves_cache(){
        let folder=std::env::temp_dir().join(format!("dlc-test-{}",rand::random::<u64>()));
        let path=folder.join("dlc.json");
        let p=br#"{"schemaVersion":1,"titles":[{"titleId":"33","packs":[{"kind":"base","name":"Base","achievements":[{"id":"0","name":"A"}]}]}]}"#;
        let h=br#"{"schemaVersion":1,"titles":[{"titleId":"34","packs":[{"kind":"dlc","name":"Extra","achievements":[{"id":"4","name":"B"}]}]}]}"#;
        let g=save(&path,p,h).unwrap();
        assert_eq!(g.len(),2);assert_eq!(g["34"][0].1,"Extra (Add-on)");
        let stored=fs::read(&path).unwrap();
        assert!(save(&path,p,b"{}").is_err());
        assert_eq!(stored,fs::read(&path).unwrap());
        assert_eq!(merge(file(&path).unwrap().as_array().unwrap()).unwrap(),g);
        assert!(get().is_err());
        fs::remove_file(&path).unwrap();fs::remove_dir(&folder).unwrap();
    }
}
