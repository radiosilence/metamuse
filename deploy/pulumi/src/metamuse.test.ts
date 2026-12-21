import { expect, it } from "vitest";
import { ingress } from "./metamuse.ts";

const koan = { "app.kubernetes.io/name": "koan" };
const inside = { from: [{ podSelector: { matchLabels: koan } }], ports: [{ protocol: "TCP", port: 8080 }] };

it("admits only the callers named to the port that needs no key", () => {
  expect(ingress([koan], false)).toEqual([inside]);
  const [first, second] = ingress([koan], true);
  expect(first).toEqual(inside);
  expect(second?.ports).toEqual([{ protocol: "TCP", port: 8081 }]);
});

it("admits nobody when nobody is named", () => {
  expect(ingress([], false)).toEqual([]);
});
