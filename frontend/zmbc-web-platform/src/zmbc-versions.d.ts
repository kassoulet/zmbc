/** Build-time version/size data for the About page component table. */
declare module "virtual:zmbc-versions" {
  export interface ComponentInfo {
    name: string;
    version: string;
    size: string;
  }

  export const components: ComponentInfo[];
  export const versionNotes: string;
  /** Short git hash of the tree the bundle was built from ("" if unavailable). */
  export const gitCommit: string;
  /** HTTPS URL of the commit page for gitCommit ("" if unavailable). */
  export const gitCommitUrl: string;
  /** Application version from package.json. */
  export const appVersion: string;
}
