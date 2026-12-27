import type { Random } from './harness.ts';

export const NUMBERS = [
  '0', '-0', '-0.0', '1', '-1', '9007199254740991', '9007199254740992', '9007199254740993', '-9007199254740993', '12345678901234567890',
  '1e21', '1e20', '123456789012345680000', '1e-6', '1e-7', '0.000001', '0.0000001', '1.5', '100', '1E2', '1e+2', '1e400', '-1e400', '1e-400', '5e-324',
  '4.9e-324', '2.4e-324', '1.7976931348623157e308', '1.7976931348623159e308', '0.1', '0.30000000000000004', '3.14159265358979323846', '4.35', '1.0', '2.50e3',
  '729456352558012.25', '729456352558012.75', '-729456352558012.25', '1893456000000', '1893456000000.7', '-1893456000000.5', '0e999999999999', '1e99999999999', '4503599627370497.5', '9.5367431640625e-7',
];
export const BAD_NUMBERS = ['01', '.5', '1.', '+1', '-', '1e', '1e+', '0x10', 'NaN', 'Infinity', '-Infinity', '1_000', '00', '-01', '1.e3', '--1'];
export const STRINGS = [
  '""', '"a"', '"日本語"', '"😀"', '"\\ud83d\\ude00"', '"\\uD83D"', '"\\ude00"', '"\\ude00\\ud83d"', '"\\ud83d\\ud83d\\ude00"', '"\\ud83dx"', '"\\ud83d\\n"',
  '"\\u0000"', '"\\u001f\\u007f"', '"\\b\\f\\n\\r\\t\\/\\\\\\""', '"/"', '"a\\\\b"', '"\\u2028\\u2029"', '"\u2028"', '"\\u00e9é"', '"e\\u0301"', '"\\uFEFF"', '"\uFFFD"',
  '"__proto__"', '"</script>"', '"\u{10FFFF}\u{E000}\uFFFF"', '"\\uD800\\u0041"', '"\x7f"', '"\\u0061"',
];
export const BAD_STRINGS = ['"', '"\\x41"', '"\\u12"', '"\\u12g4"', "'a'", '"\n"', '"\t"', '"\x00"', '"\\"', '"\\u{41}"', '"a', '"\\U0041"', '"\\ud83d\\u"'];
export const KEYS = ['"a"', '"b"', '"a"', '"\\u0061"', '"10"', '"2"', '"1"', '"01"', '"-1"', '"1.5"', '"4294967294"', '"4294967295"', '"4294967296"', '"__proto__"', '"constructor"', '""',
  '"toJSON"', '"\\ud800"', '"😀"', '"length"', '"9007199254740993"'];
const SPACES = ['', '', '', '', ' ', '\n', '\t', '\r', ' \r\n\t '];
const BAD_SPACES = ['\v', '\f', '\u00a0', '\ufeff', '\u3000', '/**/', '//\n', '\0'];

/** いちばん短い書き方が2つあり、どちらも元の数から同じだけ離れていることが多い小数（2^49〜2^51 の .25 と .75） */
export const tiedNumber = (r: Random): string => `${r.chance(0.5) ? '-' : ''}${2 ** 49 + r.int(2 ** 51 - 2 ** 49)}.${r.pick(['25', '75'])}`;

/** 食い違いやすい所を集めた、でたらめな JSON の文字列。broken なら、正しくないものも混ざる */
export function oddJson(r: Random, depth = 4, broken = false): string {
  const sp = (): string => (broken && r.chance(0.01) ? r.pick(BAD_SPACES) : r.pick(SPACES));
  const bad = broken && r.chance(0.03);
  const kind = r.int(depth > 0 ? 7 : 4);
  const list = (one: () => string): string => {
    const all = Array.from({ length: r.int(5) }, one).join(',');
    return bad ? r.pick([`${all},`, `,${all}`, all.replace(',', ''), all]) : all;
  };
  const value = ((): string => {
    if (kind === 0) return r.pick(bad ? BAD_NUMBERS : NUMBERS);
    if (kind === 1) return bad ? r.pick(BAD_NUMBERS) : `${r.chance(0.5) ? '-' : ''}${r.int(1e9)}${r.chance(0.5) ? `.${r.int(1e9)}` : ''}${r.chance(0.5) ? `e${r.int(640) - 320}` : ''}`;
    if (kind === 2) return r.pick(bad ? BAD_STRINGS : STRINGS);
    if (kind === 3) return r.pick(bad ? ['nul', 'True', 'undefined', 'tru', 'nulll', ''] : ['null', 'true', 'false', '{}', '[]']);
    if (kind === 4) return `[${list(() => oddJson(r, depth - 1, broken))}${bad ? '' : ']'}`;
    return `{${list(() => `${sp()}${bad ? 'a' : r.pick(KEYS)}${sp()}${bad ? '' : ':'}${oddJson(r, depth - 1, broken)}`)}${bad ? '' : '}'}`;
  })();
  return sp() + value + sp();
}
/** 数バイトだけ壊す。UTF-8 としても正しくなくなることがある */
export function damage(r: Random, raw: Buffer): Buffer {
  let out = Buffer.from(raw);
  for (let i = r.int(3); i >= 0; i--) {
    const at = r.int(out.length + 1);
    const junk = r.chance(0.5) ? r.bytes(1 + r.int(4)) : Buffer.from(r.pick(['"', '\\', '{', '}', '[', ']', ',', ':', '0', '-', 'e', '\\u', ' ', '\xed\xa0\x80']), 'latin1');
    out = Buffer.concat([out.subarray(0, at), r.chance(0.6) ? junk : Buffer.alloc(0), out.subarray(at + r.int(3))]);
  }
  return out;
}
/** JSON の仕様ではなく JavaScript に合わせるための、中身の読み書きの答え */
export function answer(text: string): string | null {
  try {
    return JSON.stringify(JSON.parse(text));
  } catch {
    return null;
  }
}
