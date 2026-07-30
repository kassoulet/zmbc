/** Build-time version/size data for the About page component table. */
declare module "virtual:zmbc-versions" {
  export interface ComponentInfo {
    name: string;
    version: string;
    size: string;
  }

  export const components: ComponentInfo[];
  export const versionNotes: string;
}
