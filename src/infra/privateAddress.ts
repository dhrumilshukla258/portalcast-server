// Addresses a server-side fetch of an address someone else chose must never reach: this machine,
// the home network, carrier and test ranges, multicast. IPv4 written inside IPv6 (::ffff:10.0.0.1,
// 64:ff9b::, 2002:) counts as that IPv4 address.

import net from "net";

const blocked = new net.BlockList();
for (const [address, bits] of [
  ["0.0.0.0", 8], ["10.0.0.0", 8], ["100.64.0.0", 10], ["127.0.0.0", 8], ["169.254.0.0", 16], ["172.16.0.0", 12],
  ["192.0.0.0", 24], ["192.168.0.0", 16], ["198.18.0.0", 15], ["224.0.0.0", 4], ["240.0.0.0", 4],
] as const) blocked.addSubnet(address, bits, "ipv4");
for (const [address, bits] of [["::", 128], ["::1", 128], ["fc00::", 7], ["fe80::", 10], ["fec0::", 10], ["ff00::", 8]] as const) {
  blocked.addSubnet(address, bits, "ipv6");
}

// The part of those a home or container network uses (198.18: what a VPN router's name server
// answers for every host).
const home = new net.BlockList();
for (const [address, bits] of [["10.0.0.0", 8], ["100.64.0.0", 10], ["172.16.0.0", 12], ["192.168.0.0", 16], ["198.18.0.0", 15]] as const) home.addSubnet(address, bits, "ipv4");
home.addSubnet("fc00::", 7, "ipv6");

const linkLocal = new net.BlockList();
linkLocal.addSubnet("169.254.0.0", 16, "ipv4");
linkLocal.addSubnet("fe80::", 10, "ipv6");

/** The eight groups of an IPv6 address, or null. */
function groups(address: string): number[] | null {
  let text = address.split("%")[0];
  const dotted = /^(.*:)(\d+)\.(\d+)\.(\d+)\.(\d+)$/.exec(text);
  if (dotted) {
    const [a, b, c, d] = dotted.slice(2).map(Number);
    text = `${dotted[1]}${((a << 8) | b).toString(16)}:${((c << 8) | d).toString(16)}`;
  }
  const [head, tail, more] = text.split("::");
  if (more !== undefined) return null;
  const parse = (s: string | undefined) => (s ? s.split(":").map((g) => parseInt(g, 16)) : []);
  const left = parse(head), right = parse(tail);
  const all = tail === undefined ? left : [...left, ...new Array(Math.max(0, 8 - left.length - right.length)).fill(0), ...right];
  return all.length === 8 && all.every((g) => Number.isInteger(g) && g >= 0 && g <= 0xffff) ? all : null;
}

/** The IPv4 address an IPv6 one carries (mapped, compatible, NAT64, 6to4), or null. */
function embeddedV4(g: number[]): string | null {
  const at = (i: number) => `${g[i] >> 8}.${g[i] & 255}.${g[i + 1] >> 8}.${g[i + 1] & 255}`;
  const zero = (n: number) => g.slice(0, n).every((x) => x === 0);
  if (zero(5) && (g[5] === 0xffff || g[5] === 0) && (g[6] || g[7] > 1)) return at(6);
  if (zero(4) && g[4] === 0xffff && g[5] === 0) return at(6);
  if (g[0] === 0x64 && g[1] === 0xff9b) return at(6);
  if (g[0] === 0x2002) return at(1);
  return null;
}

/** Whether `list` holds the address; `otherwise` for text that is not an address. */
function within(list: net.BlockList, address: string, otherwise: boolean): boolean {
  if (net.isIPv4(address)) return list.check(address, "ipv4");
  if (!net.isIPv6(address)) return otherwise;
  const g = groups(address);
  if (!g) return otherwise;
  const v4 = embeddedV4(g);
  if (v4) return list.check(v4, "ipv4");
  return list.check(g.map((x) => x.toString(16)).join(":"), "ipv6");
}

/** True for an address that is not on the public internet, and for anything that is not an address. */
export function isNotPublicAddress(address: string): boolean {
  return within(blocked, address, true);
}

/** True for an address of a home or container network (never this machine or a link-local one). */
export function isHomeAddress(address: string): boolean {
  return within(home, address, false);
}

/** True for a public IPv4 address, also one written inside an IPv6 one. */
export function isPublicV4(address: string): boolean {
  if (net.isIPv4(address)) return !blocked.check(address, "ipv4");
  const g = net.isIPv6(address) ? groups(address) : null;
  const v4 = g && embeddedV4(g);
  return v4 !== null && !blocked.check(v4, "ipv4");
}

/** True for a link-local address: no server has one, but a cloud's own machine data does (169.254.169.254). */
export function isLinkLocalAddress(address: string): boolean {
  return within(linkLocal, address, false);
}
