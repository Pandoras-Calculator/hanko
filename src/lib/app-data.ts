import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { api, errorText, type AuthStatus, type ForgeAccounts, type GitOverview, type ProfileView, type Update, type WrapperStatus } from "@/api";
import type { DotState } from "@/components/status-dot";
import { shellArg } from "@/lib/names";

/** Per folder: its glab/gh login, `"error"` if the check failed. Missing = still checking. */
export type FolderAuth = Record<string, AuthStatus | "error">;

/**
 * Everything the shell shows: profiles, the native ~/.gitconfig overview, each folder's
 * glab/gh login, logins still in the global config, and the state of the glab/gh wrapper.
 */
export function useAppData() {
  const [profiles, setProfiles] = useState<ProfileView[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [overview, setOverview] = useState<GitOverview | null>(null);
  // Last load error per source, cleared by the next success. Without profiles or an overview
  // the page cannot render, so App shows these with a retry instead.
  const [profilesError, setProfilesError] = useState<string | null>(null);
  const [overviewError, setOverviewError] = useState<string | null>(null);
  const [auth, setAuth] = useState<FolderAuth>({});
  const [globals, setGlobals] = useState<ForgeAccounts[] | null>(null);
  const [wrapper, setWrapper] = useState<WrapperStatus | null>(null);
  const [update, setUpdate] = useState<Update | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  // For `catchUp`, which must not change with every render.
  const profilesRef = useRef(profiles);
  const authRef = useRef(auth);
  useEffect(() => {
    profilesRef.current = profiles;
    authRef.current = auth;
  }, [profiles, auth]);
  // Only the newest check per folder may write its result.
  const authRun = useRef<Record<string, number>>({});

  const reloadAuth = useCallback(async (list: ProfileView[]) => {
    await Promise.all(
      list
        .filter((p) => p.forge && p.forgeHost)
        .map(async (p) => {
          const run = (authRun.current[p.id] = (authRun.current[p.id] ?? 0) + 1);
          let next: AuthStatus | "error";
          try {
            next = await api.authStatus(p.id);
          } catch {
            next = "error";
          }
          if (authRun.current[p.id] === run) setAuth((a) => ({ ...a, [p.id]: next }));
        }),
    );
  }, []);

  // Before the first look at `~/.gitconfig` works, the page shows the error (see `loadError`). Later it keeps the last state.
  const hasOverview = useRef(false);
  const overviewFailed = (error: string) => {
    setOverviewError(error);
    if (hasOverview.current) toast.error("Could not read ~/.gitconfig", { description: error });
  };

  const reload = useCallback(async () => {
    try {
      const list = await api.listProfiles();
      setProfiles(list);
      setProfilesError(null);
      return list;
    } catch (e) {
      setProfilesError(errorText(e));
      return [];
    } finally {
      setLoaded(true);
    }
  }, []);

  const reloadOverview = useCallback(async () => {
    try {
      setOverview(await api.gitOverview());
      setOverviewError(null);
      hasOverview.current = true;
    } catch (e) {
      overviewFailed(errorText(e));
    }
  }, []);

  const reloadGlobals = useCallback(async () => {
    try {
      setGlobals(await api.globalLogins());
    } catch (e) {
      toast.error("Could not check the global sign-ins", { description: errorText(e) });
    }
  }, []);

  const reloadWrapper = useCallback(async () => {
    try {
      setWrapper(await api.wrapperStatus());
    } catch {
      setWrapper(null);
    }
  }, []);

  const reloadAll = useCallback(async () => {
    setRefreshing(true);
    await Promise.all([reload().then(reloadAuth), reloadOverview(), reloadGlobals(), reloadWrapper()]);
    setRefreshing(false);
  }, [reload, reloadAuth, reloadOverview, reloadGlobals, reloadWrapper]);

  /** Both lists, committed in the same render. */
  const loadProfiles = useCallback(async () => {
    const [list, ov] = await Promise.allSettled([api.listProfiles(), api.gitOverview()]);
    if (list.status === "fulfilled") {
      setProfiles(list.value);
      setProfilesError(null);
      reloadAuth(list.value);
    } else {
      setProfilesError(errorText(list.reason));
    }
    if (ov.status === "fulfilled") {
      setOverview(ov.value);
      setOverviewError(null);
      hasOverview.current = true;
    } else {
      overviewFailed(errorText(ov.reason));
    }
  }, [reloadAuth]);

  /** mate companions follow the folders; says so if something changed. */
  const syncCompanions = useCallback(async () => {
    try {
      const r = await api.syncCompanions();
      for (const c of r.assigned) toast.success(`mate companion now belongs to “${c.folder}”`, { description: `${c.path}\nTo undo: hanko unlink ${shellArg(c.path)}` });
      for (const c of r.released)
        toast.warning("mate companion fits several folders", {
          description: `${c.path} uses your default identity again. To link it: hanko link <folder> ${shellArg(c.path)} (${c.candidates.join(", ")})`,
        });
      for (const c of r.failed) toast.warning("Could not link mate companion", { description: `${c.path}: ${c.error}` });
      if (r.assigned.length + r.released.length > 0) await loadProfiles();
    } catch (e) {
      toast.warning("Could not check mate companions", { description: errorText(e) });
    }
  }, [loadProfiles]);

  /**
   * After a profile was saved, applied, adopted or deleted. Both lists are committed in the
   * same render, so a just-adopted rule never shows as a card and a profile at the same time.
   */
  const reloadProfiles = useCallback(async () => {
    await loadProfiles();
    void syncCompanions();
  }, [loadProfiles, syncCompanions]);

  useEffect(() => {
    reloadAll();
    syncCompanions();
    // Only a hint: without an answer there is none.
    api.updateHint().then(setUpdate, () => {});
  }, [reloadAll, syncCompanions]);

  /**
   * Back in the window: shows what was changed in the terminal meanwhile. Quick and quiet, without asking a server
   * about folders that are signed in. Unchanged folders stay the same objects, so nothing open starts over.
   */
  const catchUp = useCallback(
    async (recheckAuth: boolean) => {
      try {
        const [list, ov, wr] = await Promise.all([api.listProfiles(), api.gitOverview(), api.wrapperStatus()]);
        const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
        const known = profilesRef.current;
        const next = list.map((p) => known.find((k) => same(k, p)) ?? p);
        if (next.length !== known.length || next.some((p, i) => p !== known[i])) setProfiles(next);
        setOverview((o) => (same(o, ov) ? o : ov));
        setWrapper((w) => (same(w, wr) ? w : wr));
        const signedIn = (p: ProfileView) => {
          const a = authRef.current[p.id];
          return !!a && a !== "error" && a.authenticated;
        };
        await reloadAuth(next.filter((p) => !known.includes(p) || (recheckAuth && !signedIn(p))));
      } catch {
        // What is on the screen stays. “Check everything again” says what is wrong.
      }
    },
    [reloadAuth],
  );

  const updateAuth = useCallback((profileId: string, s: AuthStatus) => {
    authRun.current[profileId] = (authRun.current[profileId] ?? 0) + 1;
    setAuth((a) => ({ ...a, [profileId]: s }));
  }, []);

  // Profiles that failed to load would read as "no folders yet"; a missing overview leaves no page.
  const loadError = profilesError ?? (overview ? null : overviewError);
  const adoptable = overview?.rules.filter((r) => r.adoptable).length ?? 0;
  const globalHosts = globals?.flatMap((fa) => fa.hosts) ?? [];

  return {
    profiles,
    loaded,
    overview,
    loadError,
    auth,
    globals,
    globalHosts,
    wrapper,
    setWrapper,
    update,
    refreshing,
    reloadAll,
    catchUp,
    reloadProfiles,
    reloadOverview,
    reloadGlobals,
    reloadWrapper,
    updateAuth,
    adoptable,
  };
}

export type AppData = ReturnType<typeof useAppData>;

/** The light of an SSH key file. `exists`: `null` if not known (yet). */
export const keyState = (path: string | undefined | null, exists: boolean | null): DotState => (!path ? "skip" : exists === false ? "warn" : "ok");

/** There is a sign-in, but it could not be checked, e.g. without a network or VPN. Same rule as in `forge.rs`. */
export const unchecked = (a: AuthStatus) => !a.authenticated && !a.refused && a.accounts.length > 0;

/** Cheap per-profile lights from data already loaded (no extra CLI calls). `keyExists`: `null` if not known (yet). */
export function quickStatus(p: ProfileView, auth: FolderAuth, keyExists: boolean | null) {
  const a = auth[p.id];
  const git: DotState = p.applied ? "ok" : "warn";
  const ssh = keyState(p.sshKeyPath, keyExists);
  const cli: DotState = !p.forge ? "skip" : a === undefined ? "loading" : a === "error" || unchecked(a) ? "warn" : a.authenticated ? "ok" : "fail";
  return { git, ssh, auth: cli, user: a && a !== "error" && a.authenticated ? a.user : null, refused: !!a && a !== "error" && a.refused };
}
