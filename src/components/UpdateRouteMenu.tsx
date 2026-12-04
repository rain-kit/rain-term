import { Globe, ListFilter, Network, Waypoints } from "lucide-react";
import { useState, type ReactNode } from "react";
import { proxyLabel } from "../lib/format";
import { useI18n } from "../lib/i18n";
import { useConns, useSettings, useUpdate } from "../lib/store";
import type { UpdateRoute } from "../lib/types";
import JumpPicker from "./JumpPicker";
import { Menu, type MenuItem } from "./ui";

/** 检查更新、直接更新前选择访问 GitHub 的方式：直接访问、经设置里的代理（启用了代理时）、经最近选过的服务器，或另选一台服务器。 */
export default function UpdateRouteMenu({
  onPick,
  children,
}: {
  onPick: (route: UpdateRoute) => void;
  children: (open: () => void) => ReactNode;
}) {
  const { t } = useI18n();
  const { conns } = useConns();
  const { settings } = useSettings();
  const { lastJump } = useUpdate();
  const [picking, setPicking] = useState(false);
  const last = conns.find((c) => c.id === lastJump);
  const proxy = proxyLabel(settings?.proxy);
  const items: MenuItem[] = [
    { label: t("update.direct"), icon: <Globe size={14} />, onClick: () => onPick({}) },
    ...(proxy ? [{ label: t("update.viaProxy", { proxy }), icon: <Network size={14} />, onClick: () => onPick({ proxy: true }) }] : []),
    ...(last ? [{ label: t("update.viaJump", { name: last.name }), icon: <Waypoints size={14} />, onClick: () => onPick({ via: last.id }) }] : []),
    { label: t("update.pickJump"), icon: <ListFilter size={14} />, onClick: () => setPicking(true) },
  ];
  return (
    <>
      <Menu trigger={children} items={items} />
      <JumpPicker open={picking} last={lastJump} onClose={() => setPicking(false)} onPick={(via) => onPick({ via })} />
    </>
  );
}
