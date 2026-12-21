import { expect, it } from "vitest";
import { ingress } from "./metamuse.ts";

const koan = { "app.kubernetes.io/name": "koan" };
const ports = [{ protocol: "TCP", port: 8080 }];

it("admits only the callers named until it is published", () => {
  expect(ingress([koan], false)).toEqual([{ from: [{ podSelector: { matchLabels: koan } }], ports }]);
  expect(ingress([koan], true)[0]?.from).toHaveLength(2);
});

it("admits nobody when nobody is named", () => {
  expect(ingress([], false)).toEqual([]);
});
