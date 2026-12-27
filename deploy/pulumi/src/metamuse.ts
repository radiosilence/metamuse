import * as k8s from "@pulumi/kubernetes";
import * as pulumi from "@pulumi/pulumi";
import { VERSIONS } from "./versions.ts";

/**
 * A hostname the deployment should publish, and the workload answering it.
 * `service` is the name prefix: the Service is `<prefix>-service`.
 */
export type Route = { service: string; hostname: string };

export type Deployed = { routes: Route[] };

type Labels = Record<string, string>;

const NAME = "metamuse";
const SERVICE = `${NAME}-service`;
const PORT = 8080;
/** Where the key is asked for, or strangers are told less; all that Traefik may reach. */
const PUBLIC_PORT = 8081;
/** Its Service is `metamuse-public-service`. */
const PUBLIC = `${NAME}-public`;
/** The uid the image runs as. */
const UID = 65532;

/**
 * metamuse: the cache, its queue, and the workers filling it. State is one
 * SQLite file on the node's own disk at `statePath`, so the pod is pinned to
 * that node and runs one replica. Losing the file costs only the time to fetch
 * everything again.
 *
 * Reachable by `callers` alone, unless `published`.
 */
export function createMetamuse(
  provider: k8s.Provider,
  namespace: pulumi.Input<string>,
  opts: {
    /** The node whose disk holds the database, by hostname. */
    node: string;
    /** Where on that node the database lives. */
    statePath?: string;
    /** Labels of the pods in this namespace that may call it. */
    callers: Labels[];
    /**
     * Publishes it at a hostname through Traefik, on a port of its own where
     * every request must carry `key` as a bearer token. `callers` need none.
     * The key is at least 16 printable characters.
     *
     * `open` answers strangers there as well, for anything but `changes`, which
     * says what others asked about and still needs the key.
     */
    published?: { hostname: string; key: pulumi.Input<string>; open?: boolean };
    /** A Discogs personal access token, without which Discogs is not asked. */
    discogsToken?: pulumi.Input<string>;
    /** Artists and albums kept before those longest unasked for make way. */
    maxEntities?: number;
    /**
     * Percent of each source's pace spent on improving what is held while
     * nobody asks: 25 unless given, 50 at most, and 0 for none.
     */
    idlePercent?: number;
    /** A Secret to pull the image with, while its repository is private. */
    imagePullSecret?: pulumi.Input<string>;
    limits?: { cpu: string; memory: string };
    requests?: { cpu: string; memory: string };
  },
) {
  const options = { provider };
  const labels = { app: NAME };

  const secret =
    opts.published &&
    new k8s.core.v1.Secret(
      `${NAME}-key`,
      {
        metadata: { name: `${NAME}-key`, namespace },
        stringData: { key: pulumi.output(opts.published.key).apply(usable) },
      },
      options,
    );

  const discogs =
    opts.discogsToken &&
    new k8s.core.v1.Secret(
      `${NAME}-discogs`,
      {
        metadata: { name: `${NAME}-discogs`, namespace },
        stringData: { token: opts.discogsToken },
      },
      options,
    );

  const deployment = new k8s.apps.v1.Deployment(
    NAME,
    {
      metadata: { name: NAME, namespace, labels },
      spec: {
        replicas: 1,
        // A second process on the database would do the first one's work again.
        strategy: { type: "Recreate" },
        selector: { matchLabels: labels },
        template: {
          metadata: {
            labels,
            // A changed secret restarts the pod, which reads them only at start.
            annotations: {
              ...(secret && { "metamuse/key-version": secret.metadata.resourceVersion }),
              ...(discogs && { "metamuse/discogs-version": discogs.metadata.resourceVersion }),
            },
          },
          spec: {
            nodeSelector: { "kubernetes.io/hostname": opts.node },
            automountServiceAccountToken: false,
            enableServiceLinks: false,
            ...(opts.imagePullSecret && { imagePullSecrets: [{ name: opts.imagePullSecret }] }),
            securityContext: {
              runAsNonRoot: true,
              runAsUser: UID,
              runAsGroup: UID,
              seccompProfile: { type: "RuntimeDefault" },
            },
            // kubelet creates a missing hostPath as root, which the service
            // cannot write; this hands it over, with only the ownership
            // capabilities.
            initContainers: [
              {
                name: "state",
                image: VERSIONS.alpine,
                command: ["sh", "-c", `chown ${UID}:${UID} /data && chmod 700 /data`],
                securityContext: {
                  runAsUser: 0,
                  runAsNonRoot: false,
                  allowPrivilegeEscalation: false,
                  capabilities: { drop: ["ALL"], add: ["CHOWN", "FOWNER"] },
                },
                resources: { requests: { cpu: "5m", memory: "8Mi" }, limits: { memory: "32Mi" } },
                volumeMounts: [{ name: "state", mountPath: "/data" }],
              },
            ],
            containers: [
              {
                name: NAME,
                image: VERSIONS.metamuse,
                imagePullPolicy: "IfNotPresent",
                ports: [
                  { name: "http", containerPort: PORT },
                  ...(secret ? [{ name: "public", containerPort: PUBLIC_PORT }] : []),
                ],
                env: [
                  { name: "BIND_ADDR", value: `0.0.0.0:${PORT}` },
                  { name: "DATABASE_PATH", value: "/data/metamuse.db" },
                  ...(secret
                    ? [
                        { name: "PUBLIC_BIND_ADDR", value: `0.0.0.0:${PUBLIC_PORT}` },
                        {
                          name: "PUBLIC_KEY",
                          valueFrom: { secretKeyRef: { name: secret.metadata.name, key: "key" } },
                        },
                        ...(opts.published?.open ? [{ name: "PUBLIC_OPEN", value: "true" }] : []),
                      ]
                    : []),
                  ...(discogs
                    ? [
                        {
                          name: "DISCOGS_TOKEN",
                          valueFrom: { secretKeyRef: { name: discogs.metadata.name, key: "token" } },
                        },
                      ]
                    : []),
                  ...(opts.maxEntities === undefined
                    ? []
                    : [{ name: "MAX_ENTITIES", value: String(opts.maxEntities) }]),
                  ...(opts.idlePercent === undefined
                    ? []
                    : [{ name: "IDLE_PERCENT", value: String(opts.idlePercent) }]),
                ],
                readinessProbe: { httpGet: { path: "/healthz", port: "http" }, periodSeconds: 10 },
                // The first start of a new version may read the whole database.
                // The liveness probe waits for this one, for up to ten minutes.
                startupProbe: {
                  httpGet: { path: "/healthz", port: "http" },
                  periodSeconds: 5,
                  failureThreshold: 120,
                },
                livenessProbe: {
                  httpGet: { path: "/healthz", port: "http" },
                  initialDelaySeconds: 5,
                  periodSeconds: 30,
                },
                resources: {
                  limits: opts.limits ?? { cpu: "1", memory: "256Mi" },
                  requests: opts.requests ?? { cpu: "10m", memory: "32Mi" },
                },
                securityContext: {
                  allowPrivilegeEscalation: false,
                  readOnlyRootFilesystem: true,
                  capabilities: { drop: ["ALL"] },
                },
                volumeMounts: [{ name: "state", mountPath: "/data" }],
              },
            ],
            volumes: [
              {
                name: "state",
                hostPath: { path: opts.statePath ?? "/var/lib/metamuse", type: "DirectoryOrCreate" },
              },
            ],
          },
        },
      },
    },
    { ...options, deleteBeforeReplace: true },
  );

  new k8s.core.v1.Service(
    SERVICE,
    {
      metadata: { name: SERVICE, namespace },
      spec: { selector: labels, ports: [{ port: 80, targetPort: PORT }] },
    },
    options,
  );

  if (opts.published) {
    new k8s.core.v1.Service(
      `${PUBLIC}-service`,
      {
        metadata: { name: `${PUBLIC}-service`, namespace },
        spec: { selector: labels, ports: [{ port: 80, targetPort: PUBLIC_PORT }] },
      },
      options,
    );
  }

  // In by the callers named, and Traefik where it is published. Out to DNS and
  // to public HTTPS, where the sources are. The kubelet's probes are subject
  // to neither.
  new k8s.networking.v1.NetworkPolicy(
    `${NAME}-netpol`,
    {
      metadata: { name: NAME, namespace },
      spec: {
        podSelector: { matchLabels: labels },
        policyTypes: ["Ingress", "Egress"],
        ingress: ingress(opts.callers, opts.published !== undefined),
        egress: [
          {
            to: [{ namespaceSelector: { matchLabels: { "kubernetes.io/metadata.name": "kube-system" } } }],
            ports: [
              { protocol: "UDP", port: 53 },
              { protocol: "TCP", port: 53 },
            ],
          },
          {
            to: [
              {
                ipBlock: {
                  cidr: "0.0.0.0/0",
                  except: ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16", "100.64.0.0/10"],
                },
              },
            ],
            ports: [{ protocol: "TCP", port: 443 }],
          },
        ],
      },
    },
    options,
  );

  return {
    routes: opts.published ? [{ service: PUBLIC, hostname: opts.published.hostname }] : [],
    deployment,
    /** Where callers in this namespace reach it. */
    url: `http://${SERVICE}`,
  } satisfies Deployed & Record<string, unknown>;
}

const rule = (from: object[], port: number) => ({ from, ports: [{ protocol: "TCP", port }] });

/** The server refuses to start on a key it cannot use; this fails sooner. */
export function usable(key: string) {
  const trimmed = key.trim();
  if (!/^[\x21-\x7e]{16,}$/.test(trimmed)) {
    throw new Error("metamuse's key must be at least 16 printable characters without spaces");
  }
  return trimmed;
}

/**
 * Who may connect, and to which port. An empty `from` would admit everybody, so
 * nobody is no rule.
 */
export function ingress(callers: Labels[], published: boolean) {
  return [
    ...(callers.length > 0
      ? [
          rule(
            callers.map((matchLabels) => ({ podSelector: { matchLabels } })),
            PORT,
          ),
        ]
      : []),
    ...(published
      ? [
          rule(
            [
              {
                namespaceSelector: {},
                podSelector: { matchLabels: { "app.kubernetes.io/name": "traefik" } },
              },
            ],
            PUBLIC_PORT,
          ),
        ]
      : []),
  ];
}
