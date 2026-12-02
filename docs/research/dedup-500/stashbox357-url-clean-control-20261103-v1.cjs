const cleanURL = (
  regexStr,
  url,
) => {
  if (!regexStr) return;

  const regex = new RegExp(regexStr);
  const match = regex.exec(url);

  if (match == null || match.length < 2) {
    return match?.[1];
  } else {
    match.shift();
    return match.join("");
  }
};

const regex = String.raw`(https?:\/\/(?:www\.)?(?:(.*)\.)?example\.org\/?[^?#]+)`;
const cases = [
 {url:"http://example.org/foo/bar?id=69#top", expected:"http://example.org/foo/bar"},
 {url:"https://sub.example.org/foo?id=1", expected:"https://sub.example.org/foo"}
].map(c => ({...c,actual:cleanURL(regex,c.url)}));
let invalid;try {cleanURL("[","https://example.org")} catch(e){invalid=e.name}
console.log(JSON.stringify({cases,invalid_regex_error:invalid,scope:"Original cleanURL function with TypeScript annotations stripped; Node execution only"},null,2));
