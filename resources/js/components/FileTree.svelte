<script lang="ts">
  import SquarePenIcon from "@lucide/svelte/icons/square-pen";
  import FolderPlusIcon from "@lucide/svelte/icons/folder-plus";
  import PencilLineIcon from "@lucide/svelte/icons/pencil-line";
  import Trash2Icon from "@lucide/svelte/icons/trash-2";
  import ChevronRightIcon from "@lucide/svelte/icons/chevron-right";
  import EllipsisVerticalIcon from "@lucide/svelte/icons/ellipsis-vertical";
  import {
    Menu,
    MenuContent,
    MenuItem,
    MenuItemIcon,
    MenuSeparator,
    MenuTrigger,
  } from "@ui-sdk/svelte/menu";
  import { uniqueNoteName } from "../lib/entry-names.ts";
  import { baseName, noteTitle, parentFolder } from "../lib/paths.ts";
  import { tabStopPath, visibleRows } from "../lib/tree.ts";
  import { workspace } from "../lib/state/workspace.svelte.ts";
  import EntryDialog from "./EntryDialog.svelte";
  import ConfirmDialog from "./ConfirmDialog.svelte";

  let { onOpenNote = () => {} }: { onOpenNote?: () => void } = $props();

  const rows = $derived(visibleRows(workspace.tree, workspace.expanded));
  let focused = $state<string | null>(null);
  const tabStop = $derived(tabStopPath(rows, focused));
  let tree: HTMLDivElement;
  let contextPath = $state<string | null>(null);
  let dialog = $state<{
    kind: "note" | "folder" | "rename-note" | "rename-folder";
    folder: string;
    path: string;
    initial: string;
  } | null>(null);
  let confirmPath = $state<string | null>(null);

  function newNote(folder: string): void {
    const existing =
      workspace.listing?.notes
        .filter((note) => parentFolder(note.path) === folder)
        .map((note) => baseName(note.path)) ?? [];
    dialog = { kind: "note", folder, path: "", initial: uniqueNoteName(existing, "Untitled") };
  }

  function newFolder(folder: string): void {
    dialog = { kind: "folder", folder, path: "", initial: "" };
  }

  function rename(path: string, isNote: boolean): void {
    dialog = {
      kind: isNote ? "rename-note" : "rename-folder",
      folder: "",
      path,
      initial: isNote ? noteTitle(path) : baseName(path),
    };
  }

  async function submit(name: string): Promise<void> {
    const context = dialog;
    if (!context) return;
    if (context.kind === "note") await workspace.createNote(context.folder, name);
    else if (context.kind === "folder") await workspace.createFolder(context.folder, name);
    else await workspace.renameEntry(context.path, name);
    if (window.innerWidth < 900 && context.kind === "note") onOpenNote();
  }

  function focusRow(index: number): void {
    const row = rows[index];
    if (!row) return;
    focused = row.node.path;
    requestAnimationFrame(() =>
      tree.querySelectorAll<HTMLElement>('[role="treeitem"]')[index]?.focus(),
    );
  }

  function onKeydown(event: KeyboardEvent): void {
    const target = event.target as HTMLElement;
    if (target.closest("button")) return;
    const item = target.closest<HTMLElement>('[role="treeitem"]');
    if (!item) return;
    const index = Array.from(tree.querySelectorAll('[role="treeitem"]')).indexOf(item);
    const row = rows[index];
    if (!row) return;
    const node = row.node;
    let next = index;
    switch (event.key) {
      case "ArrowDown":
        next = Math.min(rows.length - 1, index + 1);
        break;
      case "ArrowUp":
        next = Math.max(0, index - 1);
        break;
      case "Home":
        next = 0;
        break;
      case "End":
        next = rows.length - 1;
        break;
      case "ArrowRight":
        if (node.kind === "folder" && !workspace.expanded.has(node.path))
          workspace.toggleFolder(node.path);
        else if (node.kind === "folder" && node.children.length) next = index + 1;
        break;
      case "ArrowLeft":
        if (node.kind === "folder" && workspace.expanded.has(node.path))
          workspace.toggleFolder(node.path);
        else if (row.depth > 0) {
          for (let i = index - 1; i >= 0; i--)
            if (rows[i].depth === row.depth - 1) {
              next = i;
              break;
            }
        }
        break;
      case "Enter":
      case " ":
        if (node.kind === "folder") workspace.toggleFolder(node.path);
        else openNote(node.path);
        break;
      default:
        return;
    }
    event.preventDefault();
    if (next !== index) focusRow(next);
  }

  function openNote(path: string): void {
    workspace.openNote(path);
    onOpenNote();
  }
</script>

<div class="file-tree">
  {#if rows.length === 0}<p class="file-tree-empty">
      <strong>Empty vault</strong><br />No notes here yet.
    </p>{/if}
  <div role="tree" aria-label="Files" tabindex="-1" bind:this={tree}>
    {#each rows as row (row.node.path)}
      {@const node = row.node}
      <div
        class="file-tree-row"
        class:is-current={node.kind === "note" && workspace.path === node.path}
        role="treeitem"
        aria-level={row.depth + 1}
        aria-expanded={node.kind === "folder" ? workspace.expanded.has(node.path) : undefined}
        aria-selected={node.kind === "note" ? workspace.path === node.path : undefined}
        tabindex={tabStop === node.path ? 0 : -1}
        style={`--depth: ${row.depth}`}
        onfocus={() => (focused = node.path)}
        onkeydown={onKeydown}
        oncontextmenu={(event) => {
          if (!workspace.readOnly) {
            event.preventDefault();
            contextPath = node.path;
          }
        }}
        onclick={(event) => {
          if ((event.target as HTMLElement).closest("button")) return;
          node.kind === "folder" ? workspace.toggleFolder(node.path) : openNote(node.path);
        }}
      >
        {#if node.kind === "folder"}
          <ChevronRightIcon
            size={14}
            class={workspace.expanded.has(node.path) ? "tree-open" : ""}
            aria-hidden="true"
          />
        {:else}
          <span class="file-tree-spacer" aria-hidden="true"></span>
        {/if}
        <span class="file-tree-name">{node.name}</span>
        {#if !workspace.readOnly}
          <Menu
            open={contextPath === node.path}
            onOpenChange={(open) => (contextPath = open ? node.path : null)}
          >
            <MenuTrigger
              class="file-tree-actions"
              data-variant="ghost"
              data-size="sm"
              aria-label={`Actions for ${node.name}`}
              ><EllipsisVerticalIcon aria-hidden="true" /></MenuTrigger
            >
            <MenuContent align="end" aria-label={`Actions for ${node.name}`}>
              <MenuItem
                onSelect={() =>
                  newNote(node.kind === "folder" ? node.path : parentFolder(node.path))}
                ><MenuItemIcon><SquarePenIcon /></MenuItemIcon>New note</MenuItem
              >
              <MenuItem
                onSelect={() =>
                  newFolder(node.kind === "folder" ? node.path : parentFolder(node.path))}
                ><MenuItemIcon><FolderPlusIcon /></MenuItemIcon>New folder</MenuItem
              >
              {#if !(node.kind === "note" && workspace.path === node.path && workspace.missingNote)}
                <MenuSeparator />
                <MenuItem onSelect={() => rename(node.path, node.kind === "note")}
                  ><MenuItemIcon><PencilLineIcon /></MenuItemIcon>Rename</MenuItem
                >
                <MenuItem onSelect={() => (confirmPath = node.path)}
                  ><MenuItemIcon><Trash2Icon /></MenuItemIcon>Delete</MenuItem
                >
              {/if}
            </MenuContent>
          </Menu>
        {/if}
      </div>
    {/each}
  </div>
</div>

{#if dialog}
  <EntryDialog
    kind={dialog.kind}
    initial={dialog.initial}
    onsubmit={submit}
    onclose={() => (dialog = null)}
  />
{/if}
{#if confirmPath}
  {@const path = confirmPath}
  <ConfirmDialog
    {path}
    onconfirm={() => workspace.trashEntry(path)}
    onclose={() => (confirmPath = null)}
  />
{/if}
