/// <reference types="vite/client" />

interface ImportMetaEnv {
  /** Site title for branding (browser tab, page headers, footer). */
  readonly VITE_SITE_TITLE: string;
}

interface ImportMeta {
  readonly env: ImportMetaEnv;
}
