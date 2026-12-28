/**
 * サーバーと端末のやりとりの型と、両方が守る上限。
 * クラウドは data の中身を解釈しない。ここにサービス固有のものを足さない。
 */

export type Scope = 'private' | 'family';

/** サーバーの server/src/protocol.rs と同じにする */
export const LIMITS = {
  /** 1件の中身（JSON 文字列の UTF-8 バイト数） */
  dataBytes: 256 * 1024,
  /** 中身の入れ子の深さ。深すぎると、読めても返事の JSON を作れず、全端末の同期が止まる */
  dataDepth: 100,
  /** 1回に受け取るリクエスト全体 */
  bodyBytes: 2 * 1024 * 1024,
  /** 端末が1回に送る量の目安。bodyBytes より十分小さくする */
  sendBytes: 768 * 1024,
  opsPerRequest: 200,
  /** 1つの共有の切り替えで取り消せる、前の共有の数 */
  cancels: 100,
  /** 共有に付けられる版の数。送る量が sendBytes に収まる大きさにする */
  shown: 20_000,
  /** 1回の返事に入れる行数と量の目安（最低1行は入れる） */
  pageRows: 500,
  pageBytes: 1024 * 1024,
  nameChars: 64,
  /** ファイルは、この大きさに分けて送る。最後だけ短い */
  partBytes: 4 * 1024 * 1024,
  /** 1つの版が使えるファイルの数 */
  files: 100,
  /** 登録のときに言える、前のサーバーの数 */
  servers: 8,
} as const;

const ITEM = /^[A-Za-z0-9_-]{1,64}$/;
const GROUP = /^([A-Za-z0-9_-]{8,40})\.([A-Za-z0-9_-]{16,64})$/;
const FILE = /^[A-Za-z0-9_-]{16,64}$/;
const SERVICE = /^[a-z0-9][a-z0-9-]{0,31}$/;

export const isItemId = (v: unknown): v is string => typeof v === 'string' && ITEM.test(v);
export const isGroupId = (v: unknown): v is string => typeof v === 'string' && GROUP.test(v);
/** 端末が乱数で作る。短いと、ほかの人のものを当てられる */
export const isFileId = (v: unknown): v is string => typeof v === 'string' && FILE.test(v);
export const isService = (v: unknown): v is string => typeof v === 'string' && SERVICE.test(v);
export const isScope = (v: unknown): v is Scope => v === 'private' || v === 'family';

/** まとまりの ID は「持ち主の ID.乱数」。ID だけで持ち主が決まるので、他人の ID を名乗って作れない */
export const ownerOf = (group: string): string => group.slice(0, group.indexOf('.'));

/**
 * 端末が送る変更。
 * uid  : 変更1つに1つの乱数。2回届いても1回分として扱うための目印
 * at   : 書いたときの端末の時計
 * base : 書いたときに画面に出ていた版の通し番号（なければ 0）。baseVer はその版の ID
 * scope: 書いたときに画面に出ていた共有の状態
 */
interface OpBase {
  uid: string;
  group: string;
  at: number;
}
/** まとまりはいつも「自分だけ」で作る。「家族」で作るのは、作ったあとの共有として送る */
export interface GroupOp extends OpBase {
  kind: 'group';
  service: string;
}
export interface ShareOp extends OpBase {
  kind: 'share';
  scope: Scope;
  base: number;
  /**
   * 「家族」にするとき、押した画面にあった版（ver）を全部。まだ送っていない書き込みは、その uid が版になる。
   * サーバーは、家族にまだ見えていない版が1つでもここになければ断る。「自分だけ」にするときは空
   */
  shown: string[];
  /** 共有を押したときの同期の印。控えから戻す前に押したかどうかだけに使う。まだ何も届いていなければ null */
  seen: string | null;
  /** 送ったかもしれないが取り消した共有の uid。サーバーは、あとから届いても無視する */
  cancels: string[];
}
export interface PutOp extends OpBase {
  kind: 'put';
  id: string;
  data: unknown;
  scope: Scope;
  base: number;
  baseVer: string | null;
  /** この版が使うファイルの ID を全部。クラウドは data の中を読まないので、ここで伝える。なければ省く */
  files?: string[];
}
export interface DeleteOp extends OpBase {
  kind: 'delete';
  id: string;
  base: number;
  baseVer: string | null;
}
export type Op = GroupOp | ShareOp | PutOp | DeleteOp;

/** サーバーが配る、まとまりの状態 */
export interface GroupRow {
  t: 'group';
  group: string;
  service: string;
  owner: string;
  scope: Scope;
  stamp: number;
  seq: number;
}
/** もう見えないまとまり。端末は中身ごと消す */
export interface GoneRow {
  t: 'gone';
  group: string;
  seq: number;
}
/** 版が使うファイル1つ。hash は、部分ごとの SHA-256（16進）をつなげた文字の SHA-256 */
export interface FileRef {
  id: string;
  size: number;
  hash: string;
  /** 中身がサーバーにない。控えから戻したあと、中身を持つ端末がまだ送り直していない */
  missing: boolean;
}
/**
 * サーバーが配る、1件の状態。
 * seq は配る順番、rev は中身が変わったか、負けた版ができたか、「家族」になったときの番号、
 * born はこの版がいまの版になったときの番号（控えから戻して送り直しても変わらない）、ver は版の ID、stamp はサーバーが決めた「書いた時刻」。
 */
export interface ItemRow {
  t: 'item';
  group: string;
  id: string;
  deleted: boolean;
  data: unknown;
  ver: string;
  stamp: number;
  rev: number;
  born: number;
  seq: number;
  /** 消した件なら、消した版の ver。控えから戻したあとに、同じ版だけを消し直すのに使う */
  was: string | null;
  /** 消した件で、持ち主にだけ渡す。家族に最後に見えていた版の ver */
  known?: string;
  /** 使っていなければ、ない */
  files?: FileRef[];
}
export type Row = GroupRow | GoneRow | ItemRow;

/**
 * not_found    : そのまとまりが見えない（ない場合と区別しない）
 * forbidden    : 共有を切り替えられるのは持ち主だけ
 * scope_changed: 「自分だけ」のつもりで書いたが、いまは「家族」になっている
 * unseen       : 「家族」にしなかった。押した人の画面になかった中身まで見えてしまうか、控えから戻す前の共有だった。
 *                本人が中身を見て、もう一度押せばよい
 * no_file      : 使っているファイルが、ない、見えない、まだ届いていない、のどれか（区別しない）
 * invalid      : 形や大きさがおかしい
 */
export type OpStatus = 'ok' | 'not_found' | 'forbidden' | 'scope_changed' | 'unseen' | 'no_file' | 'invalid';

export interface OpResult {
  uid: string;
  status: OpStatus;
  item?: ItemRow;
  group?: GroupRow;
}

interface FromTab {
  /** 端末にデータを残さない動きでは、タブごとに画面の中身が違うので、タブを見分ける。残す動きでは null */
  tab: string | null;
}

export interface SyncRequest extends FromTab {
  /** 前回の返事でもらった印。はじめてなら null */
  token: string | null;
  /** 送る瞬間の端末の時計。サーバーの時計とのずれを直すのに使う */
  now: number;
  ops: Op[];
}
export type SyncResponse =
  | { status: 'ok'; token: string; results: OpResult[]; rows: Row[]; more: boolean }
  /** サーバーが古い時点に戻っている。端末が持っているものを recover で送り直す */
  | { status: 'rewound' }
  /** 登録し直した端末。はじめから受け取り直す */
  | { status: 'resync'; token: string };

export interface RecoverGroup {
  group: string;
  service: string;
  scope: Scope;
  stamp: number;
  rev: number;
}
export interface RecoverItem {
  group: string;
  id: string;
  deleted: boolean;
  data: unknown;
  ver: string;
  was: string | null;
  stamp: number;
  rev: number;
  born: number;
  known?: string;
  /** この端末が知っている共有の状態 */
  scope: Scope;
  files?: FileRef[];
}
/** まとまりを先に送り、中身をあとに送る。「家族」だったまとまりも、送り直しでは「家族」にしない */
export interface RecoverRequest extends FromTab {
  token: string;
  groups: RecoverGroup[];
  items: RecoverItem[];
}
export interface RecoverResponse {
  /** 送った順の結果。「家族」のはずのまとまりが「自分だけ」のままなら unseen */
  groups: OpStatus[];
  items: OpStatus[];
  /** 送り終えたら、この印ではじめから受け取り直す */
  token: string;
}

/**
 * person と secret は、前に登録していたときの、人の ID と秘密。servers は、これまでに登録したサーバーの目印（新しいほうから8つまで）。
 * 作り直し用の番号では、秘密が ID と合うときだけ、その人になる。ふつうの番号では、同じ人なのに秘密が違えば断られる
 */
export interface RegisterRequest {
  code: string;
  name: string;
  person: string | null;
  secret: string | null;
  servers: string[];
}
export interface RegisterResponse {
  key: string;
  device: string;
  person: string;
  /** 本人の端末だけに渡す。person は、これのハッシュ。画面やログに出さない */
  secret: string;
  /** サーバーの目印。作り直すと変わり、控えから戻しても変わらない。401 の返事の見出し（x-eiscloud）にも入っている */
  server: string;
}

export interface Person {
  id: string;
  name: string;
}
export interface MeResponse {
  person: string;
  device: string;
  admin: boolean;
  people: Person[];
}

export interface VersionRow {
  group: string;
  id: string;
  ver: string;
  data: unknown;
  stamp: number;
  rev: number;
  /** 書いた人 */
  person: string;
  /** 同時に直して負けた版 */
  lost: boolean;
  /** まとまりは「家族」だが、この版は「自分だけ」の間のもので、家族には見えていない */
  ownerOnly: boolean;
  files?: FileRef[];
}
export interface HistoryResponse {
  versions: VersionRow[];
  next: number | null;
}
export interface TrashRow extends VersionRow {
  service: string;
  deletedAt: number;
}
export interface TrashResponse {
  items: TrashRow[];
  next: number | null;
}

export interface DeviceInfo {
  id: string;
  person: string;
  name: string;
  createdAt: number;
}
export interface CodeResponse {
  code: string;
  person: string;
  expiresAt: number;
}

/** ファイルを送り始める。または、どこまで届いているかを尋ねる */
export interface BeginRequest {
  group: string;
  id: string;
  size: number;
  /** 分かっていれば付ける。サーバーがもう持っていれば、送らずに済む */
  hash: string | null;
  /** 控えから戻して失われた時点の印。もう見えなくなったまとまりにも、中身を送り直せる */
  lost: string | null;
  /** サーバーになくても、その人に見える版が中身を待っているときだけ始める。見えないまとまりでは、付けても変わらない */
  ask?: boolean;
}
export interface BeginResponse {
  done: boolean;
  /** ask を付けたとき、待っている版がないので始めなかった */
  wanted?: false;
  /** もう届いている部分の番号（はじめ、終わりの次） */
  have: [from: number, to: number][];
}
export interface UsageResponse {
  used: number;
  limit: number;
}

const utf8 = new TextEncoder();
export const byteLength = (s: string): number => utf8.encode(s).length;

const isShallow = (v: unknown, left: number): boolean =>
  typeof v !== 'object' || v === null || (left > 0 && Object.values(v).every((x) => isShallow(x, left - 1)));

/** 1件の中身を JSON 文字列にする。預かれないものなら、その理由を返す */
export function encodeData(data: unknown): { json: string } | { bad: 'invalid' | 'too_large' } {
  if (!isShallow(data, LIMITS.dataDepth)) return { bad: 'invalid' };
  const json = JSON.stringify(data) as string | undefined;
  if (json === undefined) return { bad: 'invalid' };
  return byteLength(json) <= LIMITS.dataBytes ? { json } : { bad: 'too_large' };
}
