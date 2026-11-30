import { Cable, Gauge, LayoutDashboard, ScrollText } from "lucide-react";
import { useEffect, useState } from "react";
import { useI18n } from "../../lib/i18n";
import { TrafficProvider, useTunnels } from "../../lib/store";
import type { TunnelView } from "../../lib/types";
import { Dialog, Segmented } from "../ui";
import ConnsPage from "./ConnsPage";
import HomePage, { type TunnelsPageId } from "./HomePage";
import LogsPage from "./LogsPage";
import TunnelEditor from "./TunnelEditor";
import TunnelsPage from "./TunnelsPage";

/** 关掉窗口再打开时停在上次看的页。 */
let lastPage: TunnelsPageId = "home";

/** 编辑器的状态：tunnel 为空表示新建，connId 是新建时预先选中的连接。 */
interface EditorState {
  tunnel: TunnelView | null;
  connId?: string;
}

/** 隧道窗口：概览、隧道、连接、日志四页，打开和关闭由 TunnelsProvider 的 dialog 控制。 */
export default function TunnelsDialog() {
  const { t } = useI18n();
  const { dialog, closeDialog } = useTunnels();
  const [page, setPage] = useState<TunnelsPageId>(lastPage);
  const [editor, setEditor] = useState<EditorState | null>(null);

  useEffect(() => {
    if (!dialog.open) {
      setEditor(null);
      return;
    }
    if (dialog.newForConn) {
      go("tunnels");
      setEditor({ tunnel: null, connId: dialog.newForConn });
    }
  }, [dialog]);

  function go(p: TunnelsPageId) {
    lastPage = p;
    setPage(p);
  }
  const edit = (tunnel: TunnelView | null) => setEditor({ tunnel });

  const nav = (
    <Segmented<TunnelsPageId>
      value={page}
      onChange={go}
      options={[
        { value: "home", label: <><LayoutDashboard size={13} />{t("tunnel.page.home")}</> },
        { value: "tunnels", label: <><Cable size={13} />{t("tunnel.page.tunnels")}</> },
        { value: "conns", label: <><Gauge size={13} />{t("tunnel.page.conns")}</> },
        { value: "logs", label: <><ScrollText size={13} />{t("tunnel.page.logs")}</> },
      ]}
    />
  );

  return (
    <>
      <Dialog
        open={dialog.open}
        onClose={closeDialog}
        divided
        width="max-w-5xl"
        bodyClassName="px-5 py-3.5"
        title={
          <span className="flex items-center gap-2">
            <span className="flex size-6 items-center justify-center rounded-md bg-accent/12 text-accent">
              <Cable size={14} />
            </span>
            {t("tunnel.title")}
          </span>
        }
      >
        <TrafficProvider>
          <div className="flex h-[78vh] max-h-[calc(100vh-9rem)] min-h-96 flex-col">
            {page === "home" && <HomePage nav={nav} onNew={() => edit(null)} onNavigate={go} />}
            {page === "tunnels" && <TunnelsPage nav={nav} onEdit={edit} />}
            {page === "conns" && <ConnsPage nav={nav} />}
            {page === "logs" && <LogsPage nav={nav} />}
          </div>
        </TrafficProvider>
      </Dialog>
      <TunnelEditor open={!!editor} tunnel={editor?.tunnel ?? null} connId={editor?.connId} onClose={() => setEditor(null)} />
    </>
  );
}
