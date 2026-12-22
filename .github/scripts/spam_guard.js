'use strict';

// Judges issue and comment text for "run this command" malware lures: the
// accounts post a plausible fix and an obfuscated download-and-run line.
// Pure on purpose, so the patterns can be tested without GitHub.

const RULES = [
  ['powershell-run', /\b(iex|invoke-expression)\b/],
  ['powershell-download', /\b(irm|iwr|invoke-restmethod|invoke-webrequest|downloadstring|downloadfile|start-bitstransfer)\b[^\n]{0,200}(\||\biex\b|;\s*&|\bstart-process\b)/],
  ['powershell-encoded', /\b(powershell|pwsh)(\.exe)?\b[^\n]{0,80}\s-(e|ec|en|enc|encodedcommand)\s+[a-z0-9+/=]{16,}/],
  ['powershell-format-host', /\{0\}[^\n]{0,60}["'][^\n]{0,40}-f\s+["']/],
  ['lolbin', /\b(mshta(\.exe)?\s+\S*(https?:|vbscript:|javascript:)|certutil(\.exe)?\s[^\n]{0,40}-urlcache|bitsadmin(\.exe)?\s[^\n]{0,40}\/transfer|regsvr32(\.exe)?\s[^\n]{0,40}\/i:\s*https?:)/],
  ['shell-pipe', /\b(curl|wget)\b[^\n|]{0,200}\|\s*(sudo\s+)?(ba|z|da)?sh\b/],
  ['shell-subst', /\b(ba|z)?sh\s+(-c\s+["']?\$\(|<\(\s*(curl|wget)\b)/],
  ['base64-run', /\bbase64\s+(-d|--decode|-D)\b[^\n]{0,40}\|\s*(sudo\s+)?(ba|z)?sh\b/],
  ['run-dialog-paste', /\b(win(dows)?\s*(key)?\s*\+\s*r)\b[\s\S]{0,300}\b(ctrl|control)\s*\+\s*v\b/],
];

// PowerShell ignores backticks and carets inside words (i`e`x), and lures use
// look-alike characters and zero-width joiners to slip past filters.
function normalize(text) {
  return String(text || '')
    .normalize('NFKC')
    .replace(/[\u200b-\u200f\u2060-\u2064\ufeff\u00ad]/g, '')
    .replace(/[`^]/g, '')
    .replace(/[\u2018\u2019\u201c\u201d]/g, '"')
    .toLowerCase();
}

function judge(text) {
  const plain = normalize(text);
  const reasons = RULES.filter(([, re]) => re.test(plain)).map(([name]) => name);
  return { spam: reasons.length > 0, reasons };
}

const TRUSTED = new Set(['OWNER', 'MEMBER', 'COLLABORATOR']);

module.exports = { judge, normalize, TRUSTED };
