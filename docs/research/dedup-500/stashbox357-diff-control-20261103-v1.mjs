import {diffURLs,diffValue,diffArray} from './evidence/stashapp--stash-box/remaining-pinned/frontend/src/utils/diff.ts';
const entry=(id,name)=>({url:'https://example.org/item',site:{id,name,icon:'icon'}});
console.log(JSON.stringify({sameNameDifferentIDs:diffURLs([entry('new','Shared')],[entry('old','Shared')]),sameIDRenamed:diffURLs([entry('same','New')],[entry('same','Old')]),changedToZero:diffValue(0,1),changedToFalse:diffValue(false,true),duplicateMultiplicity:diffArray(['a','a'],['a'],x=>x)},null,2));
