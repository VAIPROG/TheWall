//! Shared offset pagination for V3. Callers retain their route-specific limits.
use axum::http::StatusCode;

#[derive(Debug, Clone, Copy)]
pub struct PageParams {
    pub page: i64,
    pub per_page: i64,
    pub offset: i64,
}

impl PageParams {
    pub fn new(
        page: Option<i64>,
        size: Option<i64>,
        default: i64,
        max: i64,
    ) -> Result<Self, (StatusCode, String)> {
        let page = page.unwrap_or(1).max(1);
        let per_page = size.unwrap_or(default).clamp(1, max);
        let offset = (page - 1)
            .checked_mul(per_page)
            .ok_or_else(|| (StatusCode::BAD_REQUEST, "page too large".to_owned()))?;
        Ok(Self {
            page,
            per_page,
            offset,
        })
    }

    pub fn total_pages(self, total: i64) -> i64 {
        total / self.per_page + i64::from(total % self.per_page != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_and_last_page() {
        let p = PageParams::new(None, None, 20, 100).unwrap();
        assert_eq!((p.page, p.per_page, p.offset), (1, 20, 0));
        assert_eq!([0, 1, 20, 21].map(|n| p.total_pages(n)), [0, 1, 1, 2]);
        assert_eq!(p.total_pages(i64::MAX), 461168601842738791);
        assert_eq!(
            PageParams::new(Some(-1), Some(0), 20, 100)
                .unwrap()
                .per_page,
            1
        );
        assert_eq!(
            PageParams::new(Some(2), Some(300), 50, 200).unwrap().offset,
            200
        );
        assert_eq!(
            PageParams::new(Some(i64::MAX), Some(2), 20, 100)
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
    }
}
