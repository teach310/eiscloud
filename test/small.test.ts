import { test } from 'node:test';
import { Small, type SmallOptions, type Step } from './small.ts';

// これまでに見つかった穴。1手ごとに、そこから全部の端末をつないだときの姿も見る
const cases: [string, SmallOptions['devices'], SmallOptions['start'], string][] = [
  ['控えにある版を、「自分だけ」で書き直して消したあとに戻しても、消えない', ['phone', 'other'], 'あり', 'phone:自分だけ phone:書く！ phone:消す！ 戻す 戻す'],
  ['同じことを、つながらないまま続けても、消えない', ['phone', 'mac', 'other'], 'あり', 'phone:自分だけ phone:書く mac:同期 phone:消す！ 戻す mac:同期 戻す'],
  ['1台しかつながない復元をはさんでも、新しい版が勝ち、3回戻しても残る', ['phone', 'other'], 'あり', 'phone:書く！ other:同期 other:書く！ 戻す phone:同期 戻す other:同期 phone:同期 戻す phone:同期'],
  ['控えに件がなくても同じ', ['phone', 'other'], 'なし', 'phone:書く！ other:同期 other:書く！ 戻す phone:同期 戻す other:同期 phone:同期 戻す phone:同期'],
  ['新しい版を持つのが、持ち主の別の端末でも同じ', ['phone', 'mac'], 'あり', 'phone:書く！ mac:同期 mac:書く！ 戻す phone:同期 戻す mac:同期 phone:同期 戻す phone:同期'],
  ['消した印の上に古い時刻で入った版が、控えの古い版に負けない', ['phone', 'other'], '遅れ', 'phone:消す！ phone:自分だけ phone:家族 other:同期 phone:同期 戻す'],
  ['控えに、その印があっても同じ', ['phone', 'other'], '遅れ', 'phone:消す！ phone:自分だけ phone:家族 控え other:同期 phone:同期 戻す phone:同期 戻す'],
  ['消したことの引き継ぎが失われても、書いたものは残る', ['phone', 'other'], '印', 'phone:書く！ other:同期 phone:消す！ 戻す phone:同期 戻す other:同期 phone:同期'],
  ['戻したあとに、別の端末が、失われた版を持ったまま書いても、どれも残る', ['phone', 'mac', 'other'], 'あり', 'phone:書く！ mac:書く other:書く 戻す other:同期 mac:同期 phone:同期 戻す mac:書く！ phone:同期'],
  // ここから下は、全通りの試験が見つけた
  ['削除でいまの版に戻った版が、控えから戻したあと、それを見て書いた版に勝たない', ['phone', 'other'], '遅れ', 'phone:書く other:書く other:消す！ 戻す'],
  ['作り直して「自分だけ」になったまま、作り直す前の控えに戻しても、控えのあとの版は「送れなかった分」に残る', ['phone', 'other'], 'あり', 'phone:書く 戻す 作り直す 戻す'],
  ['作り直しが続いても、前の控えに戻しても、送っていない変更も消した件も、そのとおりになる', ['phone', 'mac', 'other'], 'あり', 'other:書く mac:書く！ 作り直す other:同期 作り直す phone:消す mac:同期 戻す phone:同期 作り直す'],
  ['戻したあとの版が時刻だけで負けても、勝った版が消されたら、いまの版に戻る', ['phone', 'other'], '遅れ', 'other:書く 戻す phone:書く！ phone:消す 戻す'],
  // 次の2つは、続けて2回戻したときの弱点。前の版がいまの版になるが、書き直した版は履歴に残る（test/restore.test.ts で、戻せることまで見る）
  ['同時に書いて負けた版の前の版が、戻って勝っても、どれも残る', ['phone', 'mac', 'other'], '遅れ', 'phone:書く mac:書く！ other:書く 戻す other:消す！ 戻す'],
  ['間の版を、戻したあとに書いても同じ', ['phone', 'mac', 'other'], '遅れ', 'phone:書く other:書く 戻す mac:書く！ 戻す other:消す！ 戻す'],
];
for (const [name, devices, start, steps] of cases) {
  test(`小さな場面：${name}`, async () => {
    const s = await Small.open({ devices, start, scope: 'family', steps: 0, rebuild: steps.includes('作り直す') });
    await s.play(steps.split(' ') as Step[]);
    s.end();
  });
}

// もっと長い手順は、npm run test:long -- --small 4
for (const [devices, start, scope, steps, rebuild = false] of [
  [['phone', 'other'], 'あり', 'family', 2],
  [['phone', 'other'], '遅れ', 'family', 2],
  [['phone', 'mac'], 'あり', 'private', 2],
  [['phone', 'other'], 'なし', 'private', 1],
  [['phone', 'other'], '印', 'family', 1],
  [['phone', 'mac', 'other'], 'あり', 'family', 1],
  [['phone', 'other'], 'あり', 'family', 1, true],
  [['phone', 'mac', 'other'], '遅れ', 'family', 1, true],
  [['phone', 'mac'], 'なし', 'private', 1, true],
] as const) {
  test(`小さな場面を、${steps} 手まで全通り（${devices.join('、')}、控えに${start}、${scope}${rebuild ? '、作り直しも' : ''}）`, async () => {
    const s = await Small.open({ devices, start, scope, steps, rebuild });
    await s.explore((path, e) => {
      throw new Error(`手順「${path.join(' ')}」で失敗`, { cause: e });
    });
    s.end();
  });
}
