// The address to save for what the user typed, or null if it is not a web page.
export function webAddress(typed) {
  const text = typed.trim();
  // "localhost:3000" is a host and a port, not a scheme.
  const hasScheme = /^[a-z][a-z\d+.-]*:(?!\d+([/?#]|$))/i.test(text);
  try {
    const url = new URL(hasScheme ? text : `https://${text}`);
    // Chromium takes "two words" as a host, with %20 in it.
    return ["http:", "https:"].includes(url.protocol) && !url.hostname.includes("%") ? url.href : null;
  } catch {
    return null;
  }
}
