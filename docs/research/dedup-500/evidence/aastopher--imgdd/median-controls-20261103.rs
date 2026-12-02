use image::{DynamicImage,GrayImage};
use imgddcore::hashing::ImageHash;
fn main(){let mut seed=408u64;let mut mismatch=0;let mut first=None;
for case in 0..1000 {let mut values=Vec::new();for _ in 0..64 {seed^=seed<<13;seed^=seed>>7;seed^=seed<<17;values.push((seed>>56)as u8);}
let img=DynamicImage::ImageLuma8(GrayImage::from_raw(8,8,values.clone()).unwrap());let actual=ImageHash::mhash(&img).unwrap().get_hash();let mut sorted=values.clone();sorted.sort();let median=(sorted[31]as u64+sorted[32]as u64)/2;let expected=values.iter().enumerate().fold(0u64,|h,(i,&v)|h|if v as u64>median {1u64<<(63-i)}else{0});
if actual!=expected {mismatch+=1;if first.is_none(){first=Some((case,median,actual,expected,values));}}}
println!("cases=1000 median_hash_mismatches={mismatch}");println!("first={first:?}");assert!(mismatch>0);}
