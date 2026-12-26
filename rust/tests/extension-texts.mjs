// Eklentinin metinleri: her dil tam mı, yer tutucular ve çoğul biçimleri doğru mu, koddaki anahtarlar
// tanımlı mı, kullanılmayan metin kalmış mı?
import fs from 'node:fs';

const dir = new URL('../../browser-extension/', import.meta.url);
const read = (name) => fs.readFileSync(new URL(name, dir), 'utf8');
const strings = new Function(read('strings.js') + '; return DN_STRINGS;')();
const code = ['content.js', 'background.js', 'popup.js', 'popup.html', 'ui.js'].map(read).join('\n');
const holes = (text) => [...new Set(text.match(/\{\w+\}/g) || [])].sort().join();
const problems = [];

for (const [lang, texts] of Object.entries(strings)) {
  for (const [key, english] of Object.entries(strings.en)) {
    const text = texts[key];
    if (typeof text !== typeof english) problems.push(`${lang} ${key}: eksik`);
    else if (typeof text === 'string') {
      if (holes(text) !== holes(english)) problems.push(`${lang} ${key}: yer tutucular`);
    } else {
      const rules = new Intl.PluralRules(lang);
      const forms = new Set(Array.from({ length: 200 }, (_, n) => rules.select(n)));
      if (lang === 'tr') forms.delete('one'); // Türkçede sayıdan sonra çoğul eki gelmez
      for (const form of ['other', ...forms]) if (!text[form]) problems.push(`${lang} ${key}: "${form}" biçimi yok`);
    }
  }
  for (const key of Object.keys(texts)) if (!(key in strings.en)) problems.push(`${lang} ${key}: fazla`);
  const locale = JSON.parse(read(`_locales/${lang.replace('-', '_')}/messages.json`));
  for (const key of ['extName', 'extDesc', 'cmdVideo', 'cmdFiles']) if (!locale[key]?.message) problems.push(`${lang} _locales ${key}: eksik`);
  if (locale.extDesc.message.length > 132) problems.push(`${lang} extDesc: Chrome mağazası 132 harfe izin verir`);
}

const built = /^(type|st|time)_|^pop_(checking|on|off|disabled)(_note)?$/; // adı kodda birleştirilenler
for (const key of Object.keys(strings.en)) {
  if (!built.test(key) && !code.includes(`'${key}'`) && !code.includes(`"${key}"`)) problems.push(`${key}: kullanılmıyor`);
}
for (const [, key] of code.matchAll(/['"]((?:pop|btn|toast|q|g|ctx|notif)_[a-z_]*[a-z])['"]/g)) {
  if (!(key in strings.en)) problems.push(`${key}: tanımsız`);
}

problems.forEach((p) => console.log('✗', p));
console.log(`${Object.keys(strings).length} dil, ${Object.keys(strings.en).length} metin, ${problems.length} sorun`);
process.exit(problems.length ? 1 : 0);
