import { Unplug } from "lucide-react";
import { useState, type ReactNode } from "react";
import { connApi, type DirectFix } from "../lib/api";
import { useI18n } from "../lib/i18n";
import { useToast } from "../lib/store";
import { Confirm } from "./ui";

/**
 * 连接选了经代理、但设置里没有启用代理时，在报错处把这个连接改为直接连接，成功后调用 onDone（通常是重新连接）。
 * 默认显示成状态栏里的小按钮，trigger 可以换成别的样式。
 */
export default function UseDirectButton({
  fix,
  onDone,
  trigger,
}: {
  fix: DirectFix;
  onDone?: () => void;
  trigger?: (open: () => void) => ReactNode;
}) {
  const { t } = useI18n();
  const toast = useToast();
  const [confirm, setConfirm] = useState(false);
  const open = () => setConfirm(true);
  const apply = async () => {
    try {
      await connApi.useDirect(fix.id);
      toast.success(t("conn.useDirectDone", { name: fix.name }));
      onDone?.();
    } catch (e) {
      toast.error(e);
    }
  };
  return (
    <>
      {trigger ? (
        trigger(open)
      ) : (
        <button
          type="button"
          onClick={open}
          className="flex h-5 shrink-0 items-center gap-1 rounded px-1.5 text-xs font-medium text-accent transition-colors hover:bg-subtle"
        >
          <Unplug size={12} />
          {t("conn.useDirect")}
        </button>
      )}
      <Confirm
        open={confirm}
        title={t("conn.useDirect")}
        message={t("conn.useDirectMessage", { name: fix.name })}
        onConfirm={apply}
        onClose={() => setConfirm(false)}
      />
    </>
  );
}
