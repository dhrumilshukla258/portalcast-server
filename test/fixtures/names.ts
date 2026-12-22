// A stand-in for the system's name lookup: only these names exist.
import dns from "dns";
import net from "net";

/** Answers dns.lookup from `names` (addresses answer themselves); gives the names asked for, and the hints they were asked with. */
export function stubNames(names: Record<string, string[]>): { asked: string[]; hints: number[]; restore: () => void } {
  const real = dns.lookup;
  const asked: string[] = [], hints: number[] = [];
  (dns as any).lookup = (name: string, options: any, callback: any) => {
    asked.push(name);
    hints.push(options?.hints);
    const list = net.isIP(name) ? [name] : names[name];
    if (!list) return callback(Object.assign(new Error(`getaddrinfo ENOTFOUND ${name}`), { code: "ENOTFOUND" }));
    const all = list.map((address) => ({ address, family: net.isIP(address) }));
    if (options?.all) callback(null, all);
    else callback(null, all[0].address, all[0].family);
  };
  return { asked, hints, restore: () => { (dns as any).lookup = real; } };
}
