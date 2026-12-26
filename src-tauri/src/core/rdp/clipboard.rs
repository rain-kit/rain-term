use ironrdp_cliprdr::backend::CliprdrBackend;
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardFormatName, ClipboardGeneralCapabilityFlags,
    FileContentsRequest, FileContentsResponse, FileDescriptor, FormatDataRequest,
    FormatDataResponse, LockDataId,
};

/// 剪贴板通道上需要会话循环处理的事情。
#[derive(Debug, PartialEq)]
pub enum ClipEvent {
    /// 服务器要求通告本地剪贴板的格式；初始化阶段不回复，通道就一直不会就绪。
    Announce,
    /// 服务器接受了初始化时的通告，通道就绪。
    Ready,
    /// 协商结果：服务器是否支持复制粘贴传文件。
    FilesSupported(bool),
    /// 远程复制了文本，需要取回内容。
    RemoteCopied,
    /// 远程复制了文件，参数是文件列表的格式，用它取回列表。
    RemoteFilesCopied(ClipboardFormatId),
    /// 远程复制了文本和文件以外的内容。
    RemoteOther,
    /// 远程要粘贴本地剪贴板的文本。
    DataRequested,
    /// 取回的远程文本。
    RemoteText(String),
    /// 取回远程剪贴板内容失败。
    DataFailed,
    /// 取回的远程文件列表和对应的剪贴板锁。
    RemoteFiles(Vec<FileDescriptor>, Option<u32>),
    /// 远程粘贴本地上传的文件，要读取文件内容。
    FileRequested(FileContentsRequest),
    /// 下载请求的回复，None 表示远程读取失败。
    FileData {
        stream_id: u32,
        data: Option<Vec<u8>>,
    },
    /// 远程锁定了本地剪贴板当前的文件列表，粘贴期间本地剪贴板变了也按这份列表读取。
    Locked(u32),
    Unlocked(u32),
    /// 远程接受了本地通告的剪贴板内容，之后在远程粘贴才会取到它。
    Accepted,
    /// 远程拒绝了本地通告的剪贴板内容。
    Rejected,
}

/// 共享文本和文件的剪贴板。回调里不能直接回复服务器，先记下事件，由会话循环取走处理。
#[derive(Debug, Default)]
pub struct SharedClipboard {
    events: Vec<ClipEvent>,
}

ironrdp_core::impl_as_any!(SharedClipboard);

impl SharedClipboard {
    pub fn take_events(&mut self) -> Vec<ClipEvent> {
        std::mem::take(&mut self.events)
    }
}

pub fn text_format() -> ClipboardFormat {
    ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)
}

pub fn files_negotiated(flags: ClipboardGeneralCapabilityFlags) -> bool {
    flags.contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED)
}

impl CliprdrBackend for SharedClipboard {
    fn temporary_directory(&self) -> &str {
        ""
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
            | ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED
            | ClipboardGeneralCapabilityFlags::FILECLIP_NO_FILE_PATHS
            | ClipboardGeneralCapabilityFlags::CAN_LOCK_CLIPDATA
            | ClipboardGeneralCapabilityFlags::HUGE_FILE_SUPPORT_ENABLED
    }

    fn on_ready(&mut self) {
        self.events.push(ClipEvent::Ready);
    }

    fn on_request_format_list(&mut self) {
        self.events.push(ClipEvent::Announce);
    }

    fn on_format_list_response(&mut self, ok: bool) {
        self.events.push(if ok {
            ClipEvent::Accepted
        } else {
            ClipEvent::Rejected
        });
    }

    fn on_process_negotiated_capabilities(&mut self, flags: ClipboardGeneralCapabilityFlags) {
        self.events
            .push(ClipEvent::FilesSupported(files_negotiated(flags)));
    }

    fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
        let files = formats.iter().find(|f| {
            f.name()
                .is_some_and(|n| n.value() == ClipboardFormatName::FILE_LIST.value())
        });
        self.events.push(if let Some(f) = files {
            ClipEvent::RemoteFilesCopied(f.id())
        } else if formats
            .iter()
            .any(|f| f.id() == ClipboardFormatId::CF_UNICODETEXT)
        {
            ClipEvent::RemoteCopied
        } else {
            ClipEvent::RemoteOther
        });
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        if request.format == ClipboardFormatId::CF_UNICODETEXT {
            self.events.push(ClipEvent::DataRequested);
        }
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if response.is_error() {
            self.events.push(ClipEvent::DataFailed);
            return;
        }
        if let Ok(text) = response.to_unicode_string() {
            self.events.push(ClipEvent::RemoteText(text));
        }
    }

    fn on_remote_file_list(&mut self, files: &[FileDescriptor], clip_data_id: Option<u32>) {
        self.events
            .push(ClipEvent::RemoteFiles(files.to_vec(), clip_data_id));
    }

    fn on_file_contents_request(&mut self, request: FileContentsRequest) {
        self.events.push(ClipEvent::FileRequested(request));
    }

    fn on_file_contents_response(&mut self, response: FileContentsResponse<'_>) {
        self.events.push(ClipEvent::FileData {
            stream_id: response.stream_id(),
            data: (!response.is_error()).then(|| response.data().to_vec()),
        });
    }

    fn on_lock(&mut self, data_id: LockDataId) {
        self.events.push(ClipEvent::Locked(data_id.0));
    }

    fn on_unlock(&mut self, data_id: LockDataId) {
        self.events.push(ClipEvent::Unlocked(data_id.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_events() {
        let mut c = SharedClipboard::default();
        c.on_remote_copy(&[ClipboardFormat::new(ClipboardFormatId::CF_DIB)]);
        c.on_remote_copy(&[text_format()]);
        let files = ClipboardFormat::new(ClipboardFormatId::new(0xC0FE))
            .with_name(ClipboardFormatName::FILE_LIST);
        c.on_remote_copy(&[text_format(), files]);
        c.on_format_data_response(FormatDataResponse::new_unicode_string("你好"));
        c.on_format_data_response(FormatDataResponse::new_error());
        c.on_file_contents_response(FileContentsResponse::new_error(7));
        c.on_format_list_response(true);
        c.on_format_list_response(false);
        assert_eq!(
            c.take_events(),
            vec![
                ClipEvent::RemoteOther,
                ClipEvent::RemoteCopied,
                ClipEvent::RemoteFilesCopied(ClipboardFormatId::new(0xC0FE)),
                ClipEvent::RemoteText("你好".into()),
                ClipEvent::DataFailed,
                ClipEvent::FileData {
                    stream_id: 7,
                    data: None
                },
                ClipEvent::Accepted,
                ClipEvent::Rejected,
            ]
        );
        assert!(c.take_events().is_empty());
        assert!(
            c.client_capabilities()
                .contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED)
        );
    }
}
