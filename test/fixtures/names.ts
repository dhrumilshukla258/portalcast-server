// A stand-in for the system's name lookup: only these names exist.
import dns from "dns";
import net from "net";

/** Answers dns.lookup from `names` (addresses answer themselves); gives the names asked for. */
export function stubNames(names: Record<string, string[]>): { asked: string[]; restore: () => void } {
  const real = dns.lookup;
  const asked: string[] = [];
  (dns as any).lookup = (name: string, options: any, callback: any) => {
    asked.push(name);
    const list = net.isIP(name) ? [name] : names[name];
    if (!list) return callback(Object.assign(new Error(`getaddrinfo ENOTFOUND ${name}`), { code: "ENOTFOUND" }));
    const all = list.map((address) => ({ address, family: net.isIP(address) }));
    if (options?.all) callback(null, all);
    else callback(null, all[0].address, all[0].family);
  };
  return { asked, restore: () => { (dns as any).lookup = real; } };
}
