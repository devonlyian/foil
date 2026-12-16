//! Explicit microphone access requests.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputAccess {
    Ready,
    /// A prompt granted access. Require a new Record or Monitor action.
    PromptGranted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum InputAccessError {
    #[error("Microphone access is unavailable. Check microphone permission in System Settings.")]
    Denied,
    #[error("Audio input requires CoreAudio or WASAPI Shared.")]
    Unsupported,
}

/// Call only in response to an explicit Record or Monitor action.
pub fn request_input_access() -> async_channel::Receiver<Result<InputAccess, InputAccessError>> {
    let (send, result) = async_channel::bounded(1);
    #[cfg(target_os = "macos")]
    macos::request(send);
    #[cfg(target_os = "windows")]
    complete(&send, Ok(InputAccess::Ready));
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    complete(&send, Err(InputAccessError::Unsupported));
    result
}

fn complete(
    send: &async_channel::Sender<Result<InputAccess, InputAccessError>>,
    result: Result<InputAccess, InputAccessError>,
) {
    match send.try_send(result) {
        Ok(())
        | Err(async_channel::TrySendError::Closed(_) | async_channel::TrySendError::Full(_)) => {}
    }
}

/// The hardware adapter never prompts on the control thread.
pub(crate) fn check_input_access() -> Result<(), InputAccessError> {
    #[cfg(target_os = "macos")]
    return macos::check();
    #[cfg(target_os = "windows")]
    return Ok(());
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    Err(InputAccessError::Unsupported)
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_av_foundation::{
        AVAuthorizationStatus, AVCaptureDevice, AVMediaType, AVMediaTypeAudio,
    };

    fn audio_media_type() -> Result<&'static AVMediaType, InputAccessError> {
        // SAFETY: AVMediaTypeAudio is an immutable framework constant.
        unsafe { AVMediaTypeAudio }.ok_or(InputAccessError::Denied)
    }

    fn authorization(kind: &AVMediaType) -> Result<Option<InputAccess>, InputAccessError> {
        // SAFETY: The caller passes only AVMediaTypeAudio.
        classify(unsafe { AVCaptureDevice::authorizationStatusForMediaType(kind) })
    }

    fn classify(status: AVAuthorizationStatus) -> Result<Option<InputAccess>, InputAccessError> {
        match status {
            AVAuthorizationStatus::Authorized => Ok(Some(InputAccess::Ready)),
            AVAuthorizationStatus::NotDetermined => Ok(None),
            _ => Err(InputAccessError::Denied),
        }
    }

    fn prompt_result(granted: bool) -> Result<InputAccess, InputAccessError> {
        if granted {
            Ok(InputAccess::PromptGranted)
        } else {
            Err(InputAccessError::Denied)
        }
    }

    pub(super) fn check() -> Result<(), InputAccessError> {
        authorization(audio_media_type()?)?
            .map(|_| ())
            .ok_or(InputAccessError::Denied)
    }

    pub(super) fn request(send: async_channel::Sender<Result<InputAccess, InputAccessError>>) {
        let kind = match audio_media_type() {
            Ok(kind) => kind,
            Err(error) => return complete(&send, Err(error)),
        };
        match authorization(kind) {
            Ok(None) => {
                // The block can run on any dispatch queue and owns only its sender.
                let finished = RcBlock::new(move |granted: Bool| {
                    complete(&send, prompt_result(granted.as_bool()));
                });
                // SAFETY: `kind` is AVMediaTypeAudio and the framework copies its completion block.
                unsafe {
                    AVCaptureDevice::requestAccessForMediaType_completionHandler(kind, &finished)
                };
            }
            Ok(Some(access)) => complete(&send, Ok(access)),
            Err(error) => complete(&send, Err(error)),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn permission_status_blocks_closed_and_distinguishes_prompt_grants() {
            assert_eq!(
                classify(AVAuthorizationStatus::Authorized),
                Ok(Some(InputAccess::Ready))
            );
            assert_eq!(classify(AVAuthorizationStatus::NotDetermined), Ok(None));
            for status in [
                AVAuthorizationStatus::Denied,
                AVAuthorizationStatus::Restricted,
                AVAuthorizationStatus(99),
            ] {
                assert_eq!(classify(status), Err(InputAccessError::Denied));
            }
            assert_eq!(prompt_result(true), Ok(InputAccess::PromptGranted));
            assert_eq!(prompt_result(false), Err(InputAccessError::Denied));
        }
    }
}
