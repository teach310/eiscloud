import type { HeldReason } from './store.ts';

export type CloudErrorCode =
  | 'offline' // つながらない。オンラインだけの動きでは「書けていない」の意味
  | 'unregistered' // 登録していないか、外された
  | 'bad_code' // 登録番号が違うか、期限切れ
  | 'try_later' // 登録番号の間違いが続いている
  | 'wrong_person' // この端末には別の人のデータが残っている
  | 'no_person' // 作り直し用の登録番号だが、この端末には前のデータがないか、本人だと確認できない
  | 'person_exists' // 作り直し用の登録番号だが、同じ ID の人がもうつないでいる。自分の2台目なら、ふつうの番号でつなぐ
  | 'person_taken' // 同じ ID を、別の人が引き継いでいるか、引き継ぐことになっている。この端末の中身は送っていない。管理する人に確認してもらう
  | 'changed' // 見ていた版から変わっていたので、書かなかった（ChangedError）
  | 'scope' // 確認した共有の状態と、いまの状態が違う
  | 'too_large'
  | 'full' // サーバーに、ファイルを置く場所がない
  | 'device_full' // 端末に、ファイルを置く場所がない
  | 'stopped' // オンラインだけの動きで、書き終える前に stopFile で取りやめた
  | 'server'
  | HeldReason;

export class CloudError extends Error {
  readonly code: CloudErrorCode;
  constructor(code: CloudErrorCode) {
    super(code);
    this.name = 'CloudError';
    this.code = code;
  }
}
/** 見ていた版から変わっていた。write で頼んだものは、1つも書いていない */
export class ChangedError extends CloudError {
  /** 変わっていた件の全部 */
  readonly items: { group: string; id: string }[];
  constructor(items: { group: string; id: string }[]) {
    super('changed');
    this.name = 'ChangedError';
    this.items = items;
  }
}
/** 「オンラインだけ」の動きで書けなかった */
export class NotSavedError extends CloudError {
  /** 送ったが返事がなかった。サーバーには入っているかもしれない */
  readonly maybeSaved: boolean;
  /** 同じ変更をもう一度送る。前の分が届いていても二重にならない */
  readonly retry: () => Promise<void>;
  constructor(code: CloudErrorCode, maybeSaved: boolean, retry: () => Promise<void>) {
    super(code);
    this.name = 'NotSavedError';
    this.maybeSaved = maybeSaved;
    this.retry = retry;
  }
}
