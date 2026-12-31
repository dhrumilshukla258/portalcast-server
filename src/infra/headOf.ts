import { PassThrough, pipeline, Readable } from "stream";

/** An answer's first bytes as text, at most about 64 KiB, and the whole answer with them still in front:
 *  one request serves the check and the download. Who does not use `whole` destroys it, which ends the answer. */
export async function headOf(answer: Readable, max = 65_536): Promise<{ head: string; whole: Readable }> {
  const pieces: Buffer[] = [];
  await new Promise<void>((resolve, reject) => {
    let size = 0;
    const done = () => {
      answer.pause();
      answer.off("data", take).off("end", done); // the error listener stays: one must never be without
      resolve();
    };
    const take = (piece: Buffer | string) => {
      pieces.push(Buffer.from(piece));
      size += piece.length;
      if (size >= max) done();
    };
    answer.on("data", take).once("end", done).once("error", reject);
  });
  const start = Buffer.concat(pieces);
  const whole = new PassThrough();
  whole.write(start);
  if (answer.readableEnded) whole.end();
  else pipeline(answer, whole, () => undefined); // either one ending early ends the other
  return { head: start.toString("utf8"), whole };
}
