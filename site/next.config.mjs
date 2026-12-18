/** A static site: `next build` writes plain files to `out/`, ready for GitHub Pages.
 *  Set BASE_PATH (e.g. "/parachute") when the site is served from a repository subpath. */
const basePath = process.env.BASE_PATH || "";

export default {
  output: "export",
  basePath,
  trailingSlash: true,
  images: { unoptimized: true },
  env: { NEXT_PUBLIC_BASE_PATH: basePath },
};
