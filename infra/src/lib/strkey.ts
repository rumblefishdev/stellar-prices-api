/**
 * Whether `value` is a Stellar account address: `G…` (56 characters) or a
 * muxed `M…` (69), with its version byte and CRC16 checksum right. It is the
 * check the handler makes (`Strkey::from_string` in the stellar-x402 crate),
 * so a typo fails the synth instead of leaving a deploy that sells nothing.
 */
export function isAccountAddress(value: unknown): boolean {
  if (typeof value !== 'string') return false;
  const kind = (
    {
      G: { length: 56, version: 6 << 3 },
      M: { length: 69, version: 12 << 3 },
    } as const
  )[value[0] as 'G' | 'M'];
  if (!kind || value.length !== kind.length || !/^[A-Z2-7]+$/.test(value)) {
    return false;
  }
  const bytes = base32(value);
  const body = bytes.subarray(0, bytes.length - 2);
  const crc = crc16xmodem(body);
  return (
    bytes[0] === kind.version &&
    bytes[bytes.length - 2] === (crc & 0xff) &&
    bytes[bytes.length - 1] === crc >> 8
  );
}

function base32(text: string): Uint8Array {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
  const out: number[] = [];
  let bits = 0;
  let value = 0;
  for (const c of text) {
    value = (value << 5) | alphabet.indexOf(c);
    bits += 5;
    if (bits >= 8) {
      bits -= 8;
      out.push((value >>> bits) & 0xff);
      value &= (1 << bits) - 1;
    }
  }
  return Uint8Array.from(out);
}

function crc16xmodem(bytes: Uint8Array): number {
  let crc = 0;
  for (const b of bytes) {
    crc ^= b << 8;
    for (let i = 0; i < 8; i++) {
      crc = crc & 0x8000 ? ((crc << 1) ^ 0x1021) & 0xffff : (crc << 1) & 0xffff;
    }
  }
  return crc;
}
