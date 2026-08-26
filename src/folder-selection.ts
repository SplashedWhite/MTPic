import type { SourceFolder } from "./types";

function pathComponents(path: string): string[] {
  return path
    .replaceAll("\\", "/")
    .split("/")
    .filter((component) => component.length > 0 && component !== ".");
}

export function isDescendantFolder(folder: SourceFolder, ancestor: SourceFolder): boolean {
  if (folder.storageKey !== ancestor.storageKey) return false;
  const folderPath = pathComponents(folder.relativePath);
  const ancestorPath = pathComponents(ancestor.relativePath);
  if (folderPath.length <= ancestorPath.length) return false;
  return ancestorPath.every((component, index) => folderPath[index] === component);
}

export function hasSelectedAncestor(
  folder: SourceFolder,
  selectedFolderIds: ReadonlySet<string>,
  knownFolders: ReadonlyMap<string, SourceFolder>
): boolean {
  for (const selectedId of selectedFolderIds) {
    const selectedFolder = knownFolders.get(selectedId);
    if (selectedFolder && isDescendantFolder(folder, selectedFolder)) return true;
  }
  return false;
}

export function effectiveSelectedFolders(
  selectedFolderIds: ReadonlySet<string>,
  knownFolders: ReadonlyMap<string, SourceFolder>
): SourceFolder[] {
  const selected = Array.from(selectedFolderIds)
    .map((objectId) => knownFolders.get(objectId))
    .filter((folder): folder is SourceFolder => folder !== undefined);
  return selected.filter(
    (folder) => !selected.some((ancestor) => isDescendantFolder(folder, ancestor))
  );
}

export function toggleFolderSelection(
  folder: SourceFolder,
  selectedFolderIds: ReadonlySet<string>,
  knownFolders: ReadonlyMap<string, SourceFolder>
): Set<string> {
  const next = new Set(selectedFolderIds);
  if (next.has(folder.objectId)) {
    next.delete(folder.objectId);
    return next;
  }
  if (hasSelectedAncestor(folder, next, knownFolders)) return next;

  next.add(folder.objectId);
  for (const selectedId of next) {
    if (selectedId === folder.objectId) continue;
    const selectedFolder = knownFolders.get(selectedId);
    if (selectedFolder && isDescendantFolder(selectedFolder, folder)) {
      next.delete(selectedId);
    }
  }
  return next;
}
