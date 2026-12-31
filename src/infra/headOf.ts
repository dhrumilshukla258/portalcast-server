import { Readable } from "stream";

/** The start of an answer's text, at most about 64 KiB; the rest is not fetched. */
export async function headOf(answer: Readable, max = 65_536): Promise<string> {
  const pieces: Buffer[] = [];
  let size = 0;
  try {
    for await (const piece of answer) {
      pieces.push(Buffer.from(piece));
      size += piece.length;
      if (size >= max) break;
    }
  } finally {
    answer.destroy();
  }
  return Buffer.concat(pieces).toString("utf8");
}
