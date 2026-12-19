import { AlertCircle } from "lucide-react";
import { Alert, AlertDescription } from "@/components/ui/alert";

export interface CheckoutVoucherAlertProps {
  message: string;
  disabled?: boolean;
  onRetry: () => void;
  onContinueFullPrice: () => void;
}

/**
 * Shown when a referred user's discount voucher cannot be verified before
 * checkout. Keeps retry primary so transient failures do not silently burn the
 * discount, while offering a full-price escape hatch during prolonged outages.
 */
export function CheckoutVoucherAlert({
  message,
  disabled = false,
  onRetry,
  onContinueFullPrice
}: CheckoutVoucherAlertProps) {
  return (
    <Alert variant="destructive">
      <AlertCircle className="h-4 w-4" />
      <AlertDescription className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <span>{message}</span>
        <span className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs">
          <button
            type="button"
            disabled={disabled}
            onClick={onRetry}
            className="font-medium underline underline-offset-4 hover:no-underline disabled:cursor-not-allowed disabled:opacity-50"
          >
            Try again
          </button>
          <button
            type="button"
            disabled={disabled}
            onClick={onContinueFullPrice}
            className="underline underline-offset-4 opacity-85 hover:opacity-100 hover:no-underline disabled:cursor-not-allowed disabled:opacity-50"
          >
            Continue at full price
          </button>
        </span>
      </AlertDescription>
    </Alert>
  );
}
