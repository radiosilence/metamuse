import * as k8s from "@pulumi/kubernetes";
import * as pulumi from "@pulumi/pulumi";
import { expect, it } from "vitest";
import { createMetamuse, ingress, usable } from "./metamuse.ts";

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

it("takes a key the server will, and never repeats one it will not", () => {
  expect(usable("0123456789abcdef\n")).toBe("0123456789abcdef");
  expect(() => usable("a secret")).toThrow(/^(?!.*a secret)/);
});

it("gives a start ten minutes, and passes on how much idle work to do", async () => {
  await pulumi.runtime.setMocks({
    newResource: ({ name, inputs }) => ({ id: name, state: inputs }),
    call: ({ inputs }) => inputs,
  });
  const provider = new k8s.Provider("test", {});
  const { deployment } = createMetamuse(provider, "music", { node: "here", callers: [koan], idlePercent: 0 });
  const spec = await new Promise<k8s.types.output.apps.v1.DeploymentSpec>((resolve) => {
    deployment.spec.apply(resolve);
  });
  const container = spec.template.spec.containers[0];
  const { periodSeconds, failureThreshold } = container?.startupProbe ?? {};
  expect((periodSeconds ?? 0) * (failureThreshold ?? 0)).toBe(600);
  expect(container?.env).toContainEqual({ name: "IDLE_PERCENT", value: "0" });
});

it("lets strangers in only when told to", async () => {
  await pulumi.runtime.setMocks({
    newResource: ({ name, inputs }) => ({ id: name, state: inputs }),
    call: ({ inputs }) => inputs,
  });
  const provider = new k8s.Provider("test", {});
  const opened = async (open?: boolean) => {
    const published = { hostname: "muse.test", key: "0123456789abcdef", open };
    const { deployment } = createMetamuse(provider, "music", { node: "here", callers: [koan], published });
    const spec = await new Promise<k8s.types.output.apps.v1.DeploymentSpec>((resolve) => {
      deployment.spec.apply(resolve);
    });
    return spec.template.spec.containers[0]?.env.some(({ name }) => name === "PUBLIC_OPEN");
  };
  expect(await opened()).toBe(false);
  expect(await opened(true)).toBe(true);
});
