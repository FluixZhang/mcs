import React from 'react';
import { Loader2 } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { UpgradeVersionChooser } from '../upgrades/UpgradeVersionChooser';
import { UpgradeWorkspace } from '../upgrades/UpgradeWorkspace';
import { pin } from '../upgrades/upgradeApi';
import type { useUpgrade } from '../upgrades/useUpgrade';
import type { Mod } from './modsTypes';

export interface ModsUpgradeDialogsProps {
  instanceId: string;
  mcVersion: string;
  loader: string;
  serverState?: string;
  writable: boolean;
  mods: Mod[];
  upgrade: ReturnType<typeof useUpgrade>;
  upgradeSource: Mod | null;
  setUpgradeSource: React.Dispatch<React.SetStateAction<Mod | null>>;
  awaitingCreate: boolean;
  setAwaitingCreate: React.Dispatch<React.SetStateAction<boolean>>;
  seenUpgrade: string | null;
  setSeenUpgrade: React.Dispatch<React.SetStateAction<string | null>>;
  upgradeDisabled: boolean;
  liveUpgrade: boolean;
  onClearSelected: () => void;
  onOpenMutation: (id: string) => void;
}

export const ModsUpgradeDialogs: React.FC<ModsUpgradeDialogsProps> = ({
  instanceId,
  mcVersion,
  loader,
  serverState,
  writable,
  mods,
  upgrade,
  upgradeSource,
  setUpgradeSource,
  awaitingCreate,
  setAwaitingCreate,
  seenUpgrade,
  setSeenUpgrade,
  upgradeDisabled,
  liveUpgrade,
  onClearSelected,
  onOpenMutation,
}) => (
  <>
    {upgradeSource && !awaitingCreate && (
      <UpgradeVersionChooser
        key={upgradeSource.file}
        mod={upgradeSource}
        instanceId={instanceId}
        mcVersion={mcVersion}
        loader={loader}
        disabled={upgradeDisabled}
        error={upgrade.error || upgrade.statusError || (liveUpgrade ? '已有升级任务' : '')}
        onClose={() => {
          if (!upgrade.posting) setUpgradeSource(null);
        }}
        onSelect={async release => {
          if (upgradeDisabled) return;
          setAwaitingCreate(true);
          try {
            if (
              await upgrade.submit({
                file: upgradeSource.file,
                sha512: upgradeSource.hashes.sha512,
                ...pin(release),
              })
            ) {
              setUpgradeSource(null);
              onClearSelected();
            } else {
              upgrade.setOpen(false);
            }
          } finally {
            setAwaitingCreate(false);
          }
        }}
      />
    )}

    {upgrade.creating && (
      <WorkspaceDialog
        title="模组升级"
        compact
        hidden={!upgrade.open}
        onClose={() => upgrade.setOpen(false)}
        onMinimize={() => upgrade.setOpen(false)}
        minimizeOnly
      >
        <p role="status" className="flex items-center gap-2 text-sm">
          <Loader2 size={15} className="animate-spin" />
          正在创建升级
        </p>
        <p className="mt-2 break-all text-xs">{upgradeSource?.file}</p>
      </WorkspaceDialog>
    )}

    {!upgrade.creating && upgrade.view && (upgrade.open || seenUpgrade === upgrade.view.id) && (
      <UpgradeWorkspace
        key={upgrade.view.id}
        view={upgrade.view}
        mods={mods}
        mcVersion={mcVersion}
        loader={loader}
        writable={writable}
        canRecover={['STOPPED', 'CRASHED'].includes(serverState || '')}
        pending={upgrade.posting || !upgrade.checked || !!upgrade.statusError}
        hidden={!upgrade.open}
        error={upgrade.error || upgrade.statusError}
        submit={upgrade.submit}
        onHide={() => {
          setSeenUpgrade(upgrade.view!.id);
          upgrade.setOpen(false);
        }}
        onLog={
          upgrade.view.unified_operation_id
            ? () => {
                setSeenUpgrade(upgrade.view!.id);
                upgrade.setOpen(false);
                onOpenMutation(upgrade.view!.unified_operation_id!);
              }
            : undefined
        }
      />
    )}
  </>
);
