// Независимый генератор golden-векторов (Node.js crypto, без кода проекта).
// Запуск: node scripts/generate_golden.mjs > shared/golden/contract.json
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";

const sha256 = (text) => createHash("sha256").update(Buffer.from(text, "utf8")).digest("hex");

function sortDeep(value) {
  if (Array.isArray(value)) return value.map(sortDeep);
  if (value && typeof value === "object") {
    return Object.fromEntries(
      Object.keys(value)
        .sort()
        .map((key) => [key, sortDeep(value[key])]),
    );
  }
  return value;
}

const canonical = (value) => JSON.stringify(sortDeep(value));

const root = new URL("..", import.meta.url);
const profile = JSON.parse(readFileSync(new URL("shared/golden/profile.json", root), "utf8"));
const serial = "Q2GOLDEN0001";
const fingerprint = profile.targetConstraints.fingerprint;
const profileCanonical = canonical(profile);
const profileHash = sha256(profileCanonical);
const deviceKey = sha256(`${serial}\0${fingerprint}`).slice(0, 16);
const verificationToken = (count) =>
  sha256(`${serial}\0${profileHash}\0${count}`).slice(0, 12).toUpperCase();
const planState = {
  fingerprint,
  apiLevel: "29",
  manufacturer: "SmartBox",
  model: "Q2",
  currentHome: "com.example.home",
  homePackages: ["com.android.launcher3", "com.example.home"],
  activeIme: "com.example.ime",
  activeAccessibilityServices: [],
  activeDeviceAdmins: [],
  activeVpnServices: [],
  roleDiscoveryComplete: true,
  packages: [
    {
      package: "com.example.ads",
      apkPath: "/data/app/com.example.ads-1/base.apk",
      enabled: true,
      disabled: false,
    },
    {
      package: "com.example.store",
      apkPath: "/data/app/com.example.store-1/base.apk",
      enabled: true,
      disabled: false,
    },
  ],
};
const planStateHash = sha256(canonical(planState));
const applyToken = sha256(`${serial}\0${profileHash}\0${planStateHash}`)
  .slice(0, 12)
  .toUpperCase();

console.log(
  JSON.stringify(
    {
      canonical: {
        input: { b: "тест", a: 1 },
        json: canonical({ b: "тест", a: 1 }),
        sha256: sha256(canonical({ b: "тест", a: 1 })),
      },
      deviceKey: { serial, fingerprint, value: deviceKey },
      profile: {
        canonical: profileCanonical,
        hash: profileHash,
        planState,
        planStateHash,
        applyToken,
        verificationTokenCount2: verificationToken(profile.packages.length),
        restoreTokenCount1: verificationToken(1),
      },
    },
    null,
    2,
  ) + "\n",
);
